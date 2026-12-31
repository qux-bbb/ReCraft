// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Dock panes of the gpui-kit UI (ADR-016).
//!
//! `View` renders the listing; `Functions` / `Names` / `Strings` / `Segments`
//! render real session data and jump the listing on click (S3). The remaining
//! panes still show a placeholder until their stage lands.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::base::ElementExt as _;
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::scroll::{
    ScrollableElement as _, Scrollbar, ScrollbarHandle as _, ScrollbarMode,
};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, IconName};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Bounds, ClipboardItem, Context, Entity, EntityInputHandler, EventEmitter,
    FocusHandle, Focusable, IntoElement, ListHorizontalSizingBehavior, MouseButton, Pixels, Render,
    Subscription, Task, TestSupportExt, UTF16Selection, UniformListScrollHandle, Window, div, rgb,
    uniform_list,
};

use crate::caret::CaretBlink;
use crate::metrics::px;
use crate::text_input::TextInput;
use crate::workspace::{ImportRow, StringEditDraft, StringRow, Workspace};

/// A kind of view the dock can host — not an open window instance.
///
/// Every kind owns one long-lived `PaneView` entity. Which kinds are open right
/// now is whatever the dock's live layout tree holds (`Shell::open_panes`): the
/// View menu is this catalogue of kinds, the Window menu lists the instances.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pane {
    View,
    Pseudo,
    Hex,
    Functions,
    Strings,
    Imports,
    Exports,
    Names,
    Segments,
    Structs,
    GraphOverview,
    Xrefs,
    Ai,
    Output,
}

// `all`/`key` feed the Views menu and layout persistence in S5.
#[allow(dead_code)]
impl Pane {
    /// Dock order in the default workspace layout, mirroring IDA.
    pub fn all() -> [Pane; 13] {
        [
            Pane::View,
            Pane::Pseudo,
            Pane::Hex,
            Pane::Strings,
            Pane::Structs,
            Pane::Imports,
            Pane::Exports,
            Pane::Names,
            Pane::Segments,
            Pane::Functions,
            Pane::GraphOverview,
            Pane::Xrefs,
            Pane::Output,
        ]
    }

    /// Stable id, identical to the egui build's `Pane::key()` so persisted
    /// layouts and tests can be compared across the two UIs.
    pub fn key(self) -> &'static str {
        match self {
            Pane::View => "pane_disassembly",
            Pane::Pseudo => "pane_pseudo",
            Pane::Hex => "pane_hex",
            Pane::Functions => "pane_functions",
            Pane::Strings => "pane_strings",
            Pane::Imports => "pane_imports",
            Pane::Exports => "pane_exports",
            Pane::Names => "pane_names",
            Pane::Segments => "pane_segments",
            Pane::Structs => "pane_structs",
            Pane::GraphOverview => "pane_graph_overview",
            Pane::Xrefs => "pane_xrefs",
            Pane::Ai => "pane_ai",
            Pane::Output => "pane_output",
        }
    }

    pub fn title(self, lang: crate::i18n::Lang) -> &'static str {
        use crate::i18n::pick;
        match self {
            Pane::View => pick(lang, "反汇编", "Listing"),
            Pane::Pseudo => pick(lang, "反编译", "Decompile"),
            Pane::Hex => pick(lang, "十六进制", "Hex"),
            Pane::Functions => pick(lang, "函数", "Functions"),
            Pane::Strings => pick(lang, "字符串", "Strings"),
            Pane::Imports => pick(lang, "导入", "Imports"),
            Pane::Exports => pick(lang, "导出", "Exports"),
            Pane::Names => pick(lang, "名称", "Names"),
            Pane::Segments => pick(lang, "段", "Segments"),
            Pane::Structs => pick(lang, "本地类型", "Local types"),
            Pane::GraphOverview => pick(lang, "图形概览", "Graph"),
            Pane::Xrefs => pick(lang, "交叉", "Xrefs"),
            Pane::Ai => pick(lang, "AI 助手", "AI"),
            Pane::Output => pick(lang, "输出", "Output"),
        }
    }
}

pub struct PaneView {
    kind: Pane,
    workspace: Entity<Workspace>,
    /// The list's ordinary keyboard owner. Opening or clicking a list hands the
    /// keyboard here, not to the search field, so typing never starts a filter
    /// until the user asks for search explicitly.
    focus: FocusHandle,
    /// The quick-search field's own keyboard handle (IDA's Ctrl+F filter line).
    /// Separate from `focus` so selecting a pane can no longer activate search.
    search_focus: FocusHandle,
    /// Caret, selection, IME preview and undo history for the AI prompt. The
    /// committed prompt stays in `Workspace::ai.input`; edits are written back so
    /// asking, the Analyze button and tests see the same text the field paints.
    ai_input: TextInput,
    /// Width of the prompt's text column as last painted. The column is sized by
    /// the dock, not the window, so soft wrapping reads it back from prepaint.
    /// Zero until the first paint, when the fallback width is used.
    ai_wrap_width: f32,
    /// Vertical scroll of the prompt rows once they outgrow [`AI_INPUT_MAX_ROWS`].
    ai_input_scroll: gpui_kit::ScrollHandle,
    /// Blink phase of the AI prompt's caret. Its focus handle lives on
    /// `Workspace::ai`, so the pane tracks the phase and paints the caret only
    /// while that handle owns the keyboard of an active window.
    ai_caret: CaretBlink,
    /// Window activation and prompt-focus observers for `ai_caret`, installed on
    /// the first paint (construction has no window).
    ai_caret_subscriptions: Vec<Subscription>,
    /// Per-answer copy-success feedback. It lives with the pane like DSH's
    /// per-message action state: one second of check-mark feedback without a
    /// transcript log entry.
    ai_copy: AiCopyFeedback,
    /// Scroll of the Functions list. IDA keeps the function-name column at the
    /// left and scrolls the later columns sideways when the pane is too narrow
    /// for all of them; the name column never absorbs the squeeze.
    functions_scroll: UniformListScrollHandle,
    /// Last Functions row index this pane ensured was in view. Manual scrolling
    /// stays untouched while the selected function does not change.
    last_function_cursor: Option<usize>,
    /// Shared language cell: the dock label follows a language switch live.
    lang_cell: std::sync::Arc<std::sync::atomic::AtomicU8>,
    /// Live keyboard-shortcut bindings shared with the settings window.
    shortcuts: crate::shortcuts::SharedShortcuts,
    /// Uncommitted IME composition (pinyin and the like) shown at the caret.
    ime_marked: Option<String>,
    /// Which inline editor the composition belongs to.
    ime_owner: Option<PaneEdit>,
}

/// How long a copied answer shows its check mark and "copied" tooltip, matching
/// DSH's message copy action.
const AI_COPY_FEEDBACK_DURATION: std::time::Duration = std::time::Duration::from_millis(1000);

/// Copy feedback for every answer currently showing a check mark.
#[derive(Default)]
struct AiCopyFeedback {
    copied: std::collections::HashMap<usize, AiCopiedAnswer>,
    next_token: u64,
    /// Keep each reset timer alive until it fires; finished tasks are pruned on
    /// the next copy.
    tasks: Vec<Task<()>>,
}

struct AiCopiedAnswer {
    /// The text that produced the check mark. If the message at this index is
    /// replaced (new chat, retry) the old feedback no longer applies.
    text: String,
    token: u64,
}

impl AiCopyFeedback {
    fn is_copied(&self, index: usize, text: &str) -> bool {
        self.copied
            .get(&index)
            .is_some_and(|entry| entry.text == text)
    }
}

/// The inline editors a pane renders itself; the IME handler routes committed
/// text back to the one that owns keyboard focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaneEdit {
    Filter,
    StringEdit,
    AiInput,
    Struct(usize),
}

/// Strings window column widths. egui fits its columns to the widest literal;
/// fixed widths keep every row aligned without measuring each string.
const STRING_ADDR_W: f32 = 180.0;
const STRING_LEN_W: f32 = 64.0;
const STRING_TYPE_W: f32 = 34.0;

/// Imports window geometry, matching IDA 8.3's default Imports table at 100%
/// zoom: Address 186, Ordinal 78, Name 247; Library takes the remaining width.
const IMPORT_ADDR_W: f32 = 186.0;
const IMPORT_ORDINAL_W: f32 = 78.0;
const IMPORT_NAME_W: f32 = 247.0;
const IMPORT_ROW_H: f32 = 20.0;

#[allow(dead_code)]
impl PaneView {
    pub fn new(kind: Pane, workspace: Entity<Workspace>, cx: &mut Context<Self>) -> Self {
        let lang_cell = workspace.read(cx).lang_cell.clone();
        let shortcuts = workspace.read(cx).shortcuts.clone();
        let prompt = workspace.read(cx).ai.input.clone();
        // Repaint whenever the workspace changes: the dock caches panel views, so a
        // workspace-only change (filter text, selected function row) would otherwise
        // not reach the panel until something else invalidates it.
        cx.observe(&workspace, |_, _, cx| cx.notify()).detach();
        Self {
            kind,
            workspace,
            focus: cx.focus_handle(),
            search_focus: cx.focus_handle(),
            ai_input: TextInput::multiline(&prompt),
            ai_wrap_width: 0.0,
            ai_input_scroll: gpui_kit::ScrollHandle::new(),
            ai_caret: CaretBlink::new(),
            ai_caret_subscriptions: Vec::new(),
            ai_copy: AiCopyFeedback::default(),
            functions_scroll: UniformListScrollHandle::new(),
            last_function_cursor: None,
            lang_cell,
            shortcuts,
            ime_marked: None,
            ime_owner: None,
        }
    }

    pub fn kind(&self) -> Pane {
        self.kind
    }

    /// Copy one finalized answer and keep its check-mark feedback for one
    /// second. A click while that check mark is showing is ignored, as in DSH.
    fn copy_ai_answer(&mut self, index: usize, text: String, cx: &mut Context<Self>) {
        if self.ai_copy.is_copied(index, &text) {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        self.ai_copy.next_token = self.ai_copy.next_token.wrapping_add(1);
        let token = self.ai_copy.next_token;
        self.ai_copy
            .copied
            .insert(index, AiCopiedAnswer { text, token });
        self.ai_copy.tasks.retain(|task| !task.is_ready());
        self.ai_copy.tasks.push(cx.spawn(async move |pane, cx| {
            cx.background_executor()
                .timer(AI_COPY_FEEDBACK_DURATION)
                .await;
            let _ = pane.update(cx, |pane, cx| {
                if pane
                    .ai_copy
                    .copied
                    .get(&index)
                    .is_some_and(|entry| entry.token == token)
                {
                    pane.ai_copy.copied.remove(&index);
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// Hand the keyboard to the view this pane shows, the way a click inside it would.
    /// The dock changes tabs without moving focus, so without this a Tab toggle left the
    /// keyboard on the tab that had just been hidden.
    pub fn focus_content(&self, window: &mut Window, cx: &mut App) {
        let (disasm, pseudo) = {
            let workspace = self.workspace.read(cx);
            (workspace.disasm.clone(), workspace.pseudo_view.clone())
        };
        match self.kind {
            Pane::View => disasm.update(cx, |view, cx| view.focus_view(window, cx)),
            Pane::Pseudo => pseudo.update(cx, |view, cx| view.focus_view(window, cx)),
            _ => window.focus(&self.focus, cx),
        }
    }

    /// Hand the keyboard to this pane's quick-search field. Only an explicit
    /// search invocation (Ctrl+F, a click in the box, or 搜索 menu) calls this.
    pub fn focus_search(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.search_focus, cx);
    }

    /// Panes whose body starts with the IDA-style quick-search field.
    fn has_list_filter(kind: Pane) -> bool {
        matches!(
            kind,
            Pane::Functions
                | Pane::Names
                | Pane::Xrefs
                | Pane::Strings
                | Pane::Imports
                | Pane::Exports
                | Pane::Segments
        )
    }

    /// The pane's inline editor that currently owns the keyboard, if any.
    fn ime_target(&self, window: &Window, cx: &App) -> Option<PaneEdit> {
        let workspace = self.workspace.read(cx);
        match self.kind {
            Pane::Ai if workspace.ai.focus.is_focused(window) => Some(PaneEdit::AiInput),
            Pane::Structs if workspace.struct_draft.is_some() && self.focus.is_focused(window) => {
                Some(PaneEdit::Struct(
                    workspace
                        .struct_draft
                        .as_ref()
                        .map_or(0, |draft| draft.focus),
                ))
            }
            Pane::Strings
                if workspace.string_edit.is_some()
                    && workspace.string_edit_focus.is_focused(window) =>
            {
                Some(PaneEdit::StringEdit)
            }
            _ if Self::has_list_filter(self.kind) && self.search_focus.is_focused(window) => {
                Some(PaneEdit::Filter)
            }
            _ => None,
        }
    }

    /// The committed text of the inline editor `target`.
    fn ime_base(&self, target: PaneEdit, cx: &App) -> String {
        let workspace = self.workspace.read(cx);
        match target {
            PaneEdit::Filter => workspace.filter_of(self.kind.key()).to_owned(),
            PaneEdit::StringEdit => workspace
                .string_edit
                .as_ref()
                .map(|draft| draft.text.clone())
                .unwrap_or_default(),
            PaneEdit::AiInput => self.ai_input.text().to_owned(),
            PaneEdit::Struct(field) => workspace
                .struct_draft
                .as_ref()
                .map(|draft| match field {
                    0 => draft.name.clone(),
                    1 => draft.size.clone(),
                    2 => draft.field_offset.clone(),
                    3 => draft.field_kind.clone(),
                    _ => draft.field_name.clone(),
                })
                .unwrap_or_default(),
        }
    }

    /// Write committed text back into the inline editor's own draft.
    fn ime_commit(&mut self, target: PaneEdit, text: String, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        let kind = self.kind;
        workspace.update(cx, |workspace, cx| {
            match target {
                PaneEdit::Filter => workspace.set_filter(kind.key(), text),
                PaneEdit::StringEdit => {
                    if let Some(draft) = workspace.string_edit.as_mut() {
                        draft.text = text;
                    }
                }
                PaneEdit::AiInput => workspace.ai.input = text,
                PaneEdit::Struct(field) => {
                    if let Some(draft) = workspace.struct_draft.as_mut() {
                        *match field {
                            0 => &mut draft.name,
                            1 => &mut draft.size,
                            2 => &mut draft.field_offset,
                            3 => &mut draft.field_kind,
                            _ => &mut draft.field_name,
                        } = text;
                    }
                }
            }
            cx.notify();
        });
    }

    /// The composition preview when it belongs to `edit`.
    fn ime_preview(&self, edit: PaneEdit) -> Option<&str> {
        (self.ime_owner == Some(edit))
            .then_some(self.ime_marked.as_deref())
            .flatten()
    }

    /// The composition preview while it belongs to the focused editor `target`.
    fn ime_marked_for(&self, target: PaneEdit, window: &Window, cx: &App) -> Option<&str> {
        if self.ime_owner != Some(target) || self.ime_target(window, cx) != Some(target) {
            return None;
        }
        self.ime_marked.as_deref()
    }

    /// Complete text (committed + composition) of the focused inline editor.
    fn ime_current_text(&self, window: &Window, cx: &App) -> Option<String> {
        let target = self.ime_target(window, cx)?;
        if target == PaneEdit::AiInput {
            // The prompt is a real multiline editor: it owns the composition
            // preview in its `TextInput`, so the pane-level preview is unused.
            return Some(self.ai_input.view_text());
        }
        let base = self.ime_base(target, cx);
        Some(crate::ime::combined(
            &base,
            self.ime_marked_for(target, window, cx),
        ))
    }

    /// Pick up the committed prompt from the workspace (Analyze, sending clears
    /// the field, tests) before editing or painting the AI input.
    fn sync_ai_input(&mut self, cx: &mut Context<Self>) {
        if self.kind == Pane::Ai {
            let committed = self.workspace.read(cx).ai.input.clone();
            self.ai_input.sync(&committed);
        }
    }

    /// Publish an edit so `ai_ask` and the rest of the workspace see the same
    /// text the input paints.
    fn write_ai_input(&mut self, cx: &mut Context<Self>) {
        let text = self.ai_input.text().to_owned();
        self.workspace.update(cx, |workspace, cx| {
            if workspace.ai.input != text {
                workspace.ai.input = text;
                cx.notify();
            }
        });
    }

    /// Width available to the prompt's text after reserving the overlay scrollbar.
    /// Before the first prepaint the measured width is unknown, so a conservative
    /// fallback keeps rows and hit testing deterministic for that one frame.
    fn ai_text_width(&self) -> f32 {
        if self.ai_wrap_width > 1.0 {
            let allowance = gpui_kit::base::Scrollbar::width().as_f32() + 2.0;
            (self.ai_wrap_width - allowance).max(48.0)
        } else {
            AI_INPUT_FALLBACK_WRAP_WIDTH
        }
    }

    /// Keep the caret's visual row inside the prompt viewport. The box grows with
    /// its content up to [`AI_INPUT_MAX_ROWS`]; past that, the rows scroll under the
    /// fixed viewport and typing, arrow keys and IME composition move the offset
    /// only as far as needed to reveal the caret again.
    fn ai_reveal_caret(&mut self, window: &mut Window) {
        if self.kind != Pane::Ai {
            return;
        }
        let wrap_width = self.ai_text_width();
        let view_text = self.ai_input.view_text();
        let rows =
            crate::ai_settings::prompt_rows(&self.ai_input, wrap_width, AI_INPUT_FONT_SIZE, window);
        let layout = crate::ai_settings::prompt_hit_layout(&rows, &view_text);
        let caret_row = layout.row_of(self.ai_input.caret_in_view());
        let total = rows.len().max(1);
        let visible = total.min(AI_INPUT_MAX_ROWS);
        let max_top = total.saturating_sub(visible) as f32;
        let scroll = &self.ai_input_scroll;
        let mut top = (-scroll.offset().y.as_f32() / AI_INPUT_LINE_H).round();
        top = top.clamp(0.0, max_top);
        let caret_row = caret_row as f32;
        if caret_row < top {
            top = caret_row;
        } else if caret_row >= top + visible as f32 {
            top = caret_row + 1.0 - visible as f32;
        }
        let top = top.clamp(0.0, max_top);
        scroll.set_offset(gpui_kit::point(px(0.0), px(-top * AI_INPUT_LINE_H)));
    }

    /// Show the AI prompt's caret at once and restart its half-second blink
    /// cycle. Called when the prompt gains focus or receives a click, key or IME
    /// edit.
    fn wake_ai_caret(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ai_caret.wake(window, cx, Self::tick_ai_caret);
    }

    /// One tick of the AI prompt's blink loop: keep blinking while the prompt
    /// owns the keyboard in an active window; otherwise stop with the caret
    /// ready to be shown again by the next click or key.
    fn tick_ai_caret(&mut self, epoch: u64, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let keep_blinking = self.kind == Pane::Ai
            && window.is_window_active()
            && self.workspace.read(cx).ai.focus.is_focused(window);
        self.ai_caret.tick(epoch, keep_blinking, cx)
    }

    /// Keyboard handling for the AI prompt field. Printable text arrives through
    /// the IME/input handler; this covers caret movement, selection, deletion,
    /// clipboard, undo and Enter/Esc. Enter asks, Shift+Enter inserts a line
    /// break, and Ctrl+Enter (with or without Shift) also asks. Returns whether
    /// the chord was consumed.
    fn ai_key_down(
        &mut self,
        event: &gpui_kit::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.sync_ai_input(cx);
        self.wake_ai_caret(window, cx);
        let keystroke = &event.keystroke;
        let command = keystroke.modifiers.control || keystroke.modifiers.platform;
        let shift = keystroke.modifiers.shift;
        let alt = keystroke.modifiers.alt;
        let send = {
            let shortcuts = crate::shortcuts::read(&self.shortcuts);
            shortcuts.matches(crate::shortcuts::ShortcutAction::AiSend, keystroke)
                || (shortcuts.binding(crate::shortcuts::ShortcutAction::AiSend)
                    == crate::shortcuts::ShortcutAction::AiSend.default_binding()
                    && command
                    && keystroke.key == "enter"
                    && !alt)
        };
        if send {
            self.workspace
                .update(cx, |workspace, cx| workspace.ai_ask(cx));
            cx.notify();
            return true;
        }
        if keystroke.key == "enter" && !alt {
            // Shift+Enter inserts a line break; the configured send chord (or
            // the traditional Ctrl+Enter while the default is kept) sends.
            let changed = self.ai_input.insert("\n");
            if changed {
                self.write_ai_input(cx);
                self.ai_reveal_caret(window);
                cx.notify();
            }
            return true;
        }
        if keystroke.key == "escape" && !command && !alt {
            self.ai_input.sync("");
            self.write_ai_input(cx);
            self.ai_reveal_caret(window);
            cx.notify();
            return true;
        }
        let before = self.ai_input.text().to_owned();
        let handled = match keystroke.key.as_str() {
            "left" => {
                self.ai_input.move_left(shift, command);
                true
            }
            "right" => {
                self.ai_input.move_right(shift, command);
                true
            }
            "home" => {
                self.ai_input.move_home(shift);
                true
            }
            "end" => {
                self.ai_input.move_end(shift);
                true
            }
            "up" => {
                self.ai_input.move_vertical(true, shift);
                true
            }
            "down" => {
                self.ai_input.move_vertical(false, shift);
                true
            }
            "backspace" => {
                self.ai_input.backspace(command);
                true
            }
            "delete" => {
                self.ai_input.delete(command);
                true
            }
            "a" if command && !alt => {
                self.ai_input.select_all();
                true
            }
            "c" if command && !alt => {
                if let Some(text) = self.ai_input.selected_text() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                true
            }
            "x" if command && !alt => {
                if let Some(text) = self.ai_input.cut() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                true
            }
            "v" if command && !alt => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.ai_input.insert(&text);
                }
                true
            }
            "z" if command && !alt => {
                if shift {
                    self.ai_input.redo();
                } else {
                    self.ai_input.undo();
                }
                true
            }
            "y" if command && !alt => {
                self.ai_input.redo();
                true
            }
            _ => false,
        };
        if handled {
            if self.ai_input.text() != before {
                self.write_ai_input(cx);
            }
            self.ai_reveal_caret(window);
            cx.notify();
        }
        handled
    }

    /// Mouse press in the AI prompt: place the caret at the character boundary
    /// nearest the pointer, extend a Shift selection, or select all on double click.
    fn ai_pointer_down(
        &mut self,
        index: usize,
        shift: bool,
        click_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_ai_input(cx);
        if click_count >= 2 {
            self.ai_input.end_drag();
            self.ai_input.select_all();
        } else {
            self.ai_input.place_caret(index, shift, true);
        }
        self.wake_ai_caret(window, cx);
        cx.notify();
    }

    /// Drag extension while the pointer button is held.
    fn ai_pointer_move(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.ai_input.drag_to(index) {
            cx.notify();
        }
    }

    fn ai_pointer_up(&mut self, _cx: &mut Context<Self>) {
        self.ai_input.end_drag();
    }
}

impl BasePanel for PaneView {
    /// The dock renders this as the tab label and persists it as the panel name,
    /// so it carries the language rather than a stable id. The language lives in a
    /// shared cell, so switching it relabels the tabs without a rebuild; both
    /// languages are registered by name so either layout can be restored.
    fn panel_name(&self) -> &'static str {
        self.kind.title(lang_of(&self.lang_cell))
    }
}

impl Panel for PaneView {
    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        self.kind.title(lang_of(&self.lang_cell))
    }
}

impl EventEmitter<PanelEvent> for PaneView {}

impl Focusable for PaneView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl PaneView {
    /// One platform text edit against the inline editor that has focus.
    fn ime_replace(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        composing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.ime_target(window, cx) else {
            return;
        };
        if target == PaneEdit::AiInput {
            self.sync_ai_input(cx);
            let before = self.ai_input.text().to_owned();
            let changed = self.ai_input.replace_range(range, text, composing);
            if self.ai_input.text() != before {
                self.write_ai_input(cx);
            }
            if changed {
                self.wake_ai_caret(window, cx);
                self.ai_reveal_caret(window);
                cx.notify();
            }
            return;
        }
        let base = self.ime_base(target, cx);
        let mut marked = if self.ime_owner == Some(target) {
            self.ime_marked.take()
        } else {
            None
        };
        let new_base = crate::ime::apply(&base, &mut marked, range, text, composing);
        self.ime_owner = marked.as_ref().map(|_| target);
        self.ime_marked = marked;
        self.ime_commit(target, new_base, cx);
    }
}

impl EntityInputHandler for PaneView {
    fn text_for_range(
        &mut self,
        range: std::ops::Range<usize>,
        adjusted_range: &mut Option<std::ops::Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        self.sync_ai_input(cx);
        let text = self.ime_current_text(window, cx)?;
        crate::ime::text_for_range(&text, range, adjusted_range)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let target = self.ime_target(window, cx)?;
        if target == PaneEdit::AiInput {
            self.sync_ai_input(cx);
            let input = &self.ai_input;
            let text = input.text();
            if let Some(marked) = input.marked().filter(|marked| !marked.is_empty()) {
                let caret = input.selection().caret.min(text.len());
                let end = text[..caret].encode_utf16().count() + marked.encode_utf16().count();
                return Some(UTF16Selection {
                    range: end..end,
                    reversed: false,
                });
            }
            let selection = input.selection();
            let to_utf16 = |byte: usize| text[..byte.min(text.len())].encode_utf16().count();
            let anchor = to_utf16(selection.anchor);
            let caret = to_utf16(selection.caret);
            return Some(UTF16Selection {
                range: anchor.min(caret)..anchor.max(caret),
                reversed: selection.anchor > selection.caret,
            });
        }
        let text = self.ime_current_text(window, cx)?;
        Some(crate::ime::selection_at_end(&text, None))
    }

    fn marked_text_range(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        let target = self.ime_target(window, cx)?;
        if target == PaneEdit::AiInput {
            let input = &self.ai_input;
            let marked = input.marked().filter(|marked| !marked.is_empty())?;
            let text = input.text();
            let caret = input.selection().caret.min(text.len());
            let start = text[..caret].encode_utf16().count();
            return Some(start..start + marked.encode_utf16().count());
        }
        let base = self.ime_base(target, cx);
        let marked = self.ime_marked_for(target, window, cx);
        crate::ime::marked_range(&base, marked)
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ime_target(window, cx) == Some(PaneEdit::AiInput) {
            if self.ai_input.unmark() {
                cx.notify();
            }
            return;
        }
        if self.ime_marked.take().is_some() {
            self.ime_owner = None;
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ime_replace(range, text, false, window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<std::ops::Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ime_replace(range, new_text, true, window, cx);
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: std::ops::Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(element_bounds)
    }

    fn character_index_for_point(
        &mut self,
        _point: gpui_kit::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        self.sync_ai_input(cx);
        if self.ime_target(window, cx) == Some(PaneEdit::AiInput) {
            let view = self.ai_input.view_text();
            let caret = self.ai_input.caret_in_view().min(view.len());
            return Some(view[..caret].encode_utf16().count());
        }
        let text = self.ime_current_text(window, cx)?;
        Some(text.encode_utf16().count())
    }

    fn accepts_text_input(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.ime_target(window, cx).is_some()
    }

    fn text_length_utf16(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<usize> {
        self.sync_ai_input(cx);
        let text = self.ime_current_text(window, cx)?;
        Some(text.encode_utf16().count())
    }
}

impl PaneView {
    /// A list pane with its IDA-style quick-search box (ADR-017 A1).
    ///
    /// The idle box only advertises Ctrl+F; the list owns the keyboard until
    /// Ctrl+F or a click activates the search field. Key handlers use plain
    /// closures over the workspace and focus handles, so they do not need
    /// `&mut Context<PaneView>` while render still holds a workspace read guard.
    // The pane kind, its element ids, the empty-state text and the snapshot are all
    // per-list values; bundling them into a struct would only move the call sites around.
    #[allow(clippy::too_many_arguments)]
    fn filtered_list(
        &self,
        key: &'static str,
        id: &'static str,
        empty: &'static str,
        rows: Arc<Vec<(u64, String)>>,
        total: usize,
        cursor: usize,
        lang: crate::i18n::Lang,
        filter: String,
        search_active: bool,
        view: Entity<PaneView>,
    ) -> AnyElement {
        let content = div()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(self.filter_bar(key, id, rows.len(), total, &filter, search_active, view))
            .child(div().flex_1().min_h_0().child(list_pane(
                id,
                empty,
                rows,
                total,
                cursor,
                lang,
                self.workspace.clone(),
                &self.functions_scroll,
            )))
            .into_any_element();
        self.searchable(key, content)
    }

    /// Wrap a searchable list in IDA's list-viewer key semantics. The list has
    /// its own focus handle; `Ctrl+F` moves focus to the quick-search field,
    /// while clicking the list moves it back. Typing in the list itself does
    /// nothing until the search box has actually been activated.
    fn searchable(&self, key: &'static str, content: AnyElement) -> AnyElement {
        let ws = self.workspace.clone();
        let content_focus = self.focus.clone();
        let search_focus = self.search_focus.clone();
        let shortcuts = self.shortcuts.clone();
        div()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            .on_mouse_down(MouseButton::Left, {
                let focus = content_focus.clone();
                move |_event, window, cx| window.focus(&focus, cx)
            })
            .on_key_down(
                move |event: &gpui_kit::KeyDownEvent, window, cx: &mut gpui_kit::App| {
                    // Search-box and string-edit keystrokes are handled by their
                    // own controls; this shortcut belongs to the ordinary list.
                    if !content_focus.is_focused(window) {
                        return;
                    }
                    let command =
                        event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
                    let alt = event.keystroke.modifiers.alt;
                    let search = crate::shortcuts::read(&shortcuts).matches(
                        crate::shortcuts::ShortcutAction::ListSearch,
                        &event.keystroke,
                    );
                    if search {
                        window.focus(&search_focus, cx);
                        ws.update(cx, |_, cx| cx.notify());
                        cx.stop_propagation();
                    } else if !command
                        && !alt
                        && event.keystroke.key == "escape"
                        && !ws.read(cx).filter_of(key).is_empty()
                    {
                        ws.update(cx, |workspace, cx| {
                            workspace.set_filter(key, String::new());
                            cx.notify();
                        });
                        cx.stop_propagation();
                    }
                },
            )
            .child(content)
            .into_any_element()
    }

    /// The quick-search strip a list pane carries. When idle it is only a compact
    /// clickable search box (IDA's filter line stays out of the keyboard's way);
    /// after Ctrl+F or a click it becomes the focused live filter with the
    /// `M / N` count and the Esc hint.
    #[allow(clippy::too_many_arguments)]
    fn filter_bar(
        &self,
        key: &'static str,
        id: &'static str,
        shown: usize,
        total: usize,
        filter: &str,
        active: bool,
        view: Entity<PaneView>,
    ) -> AnyElement {
        let ws = self.workspace.clone();
        let focus = self.search_focus.clone();
        let content_focus = self.focus.clone();
        let search_shortcuts = self.shortcuts.clone();
        let search_key = crate::shortcuts::read(&self.shortcuts)
            .binding_label(crate::shortcuts::ShortcutAction::ListSearch);
        let lang = lang_of(&self.lang_cell);
        let has_filter = !filter.is_empty();
        let preview = if active {
            self.ime_preview(PaneEdit::Filter).unwrap_or("")
        } else {
            ""
        };
        let shown_text = if has_filter {
            if active {
                format!("{filter}{preview}|")
            } else if preview.is_empty() {
                filter.to_owned()
            } else {
                format!("{filter}{preview}")
            }
        } else if !preview.is_empty() {
            format!("{preview}|")
        } else if active {
            crate::i18n::pick(lang, "输入要搜索的内容…", "Type to search…").to_owned()
        } else {
            crate::i18n::pick_owned(
                lang,
                format!("点击或按 {search_key} 激活搜索"),
                format!("Click or press {search_key} to search"),
            )
        };
        let bar = div()
            .id(gpui_kit::ElementId::Name(
                format!("list-filter-{id}").into(),
            ))
            .test_support()
            .track_focus(&focus)
            .h(px(22.0))
            .min_w_0()
            .px_2()
            .flex()
            .items_center()
            .gap_2()
            .bg(rgb(crate::theme::surface_1()))
            .border_b_1()
            .border_color(rgb(crate::theme::border()))
            .text_size(px(11.5))
            .text_color(rgb(crate::theme::muted()))
            .cursor_text()
            .on_mouse_down(gpui_kit::MouseButton::Left, {
                let focus = focus.clone();
                let ws = ws.clone();
                move |_event, window, cx| {
                    window.focus(&focus, cx);
                    // Keep the list root's mouse handler from taking the
                    // keyboard straight back out of the search box.
                    cx.stop_propagation();
                    ws.update(cx, |_, cx| cx.notify());
                }
            })
            .on_key_down(
                move |event: &gpui_kit::KeyDownEvent,
                      window: &mut gpui_kit::Window,
                      cx: &mut gpui_kit::App| {
                    let command =
                        event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
                    let alt = event.keystroke.modifiers.alt;
                    // Ctrl+F inside an already-active search is a no-op. Let
                    // other chords through untouched rather than inserting the
                    // chord's letter into the filter.
                    if command {
                        if !alt
                            && crate::shortcuts::read(&search_shortcuts).matches(
                                crate::shortcuts::ShortcutAction::ListSearch,
                                &event.keystroke,
                            )
                        {
                            cx.stop_propagation();
                        }
                        return;
                    }
                    if alt {
                        return;
                    }
                    match event.keystroke.key.as_str() {
                        "escape" => {
                            ws.update(cx, |workspace, cx| {
                                workspace.set_filter(key, String::new());
                                cx.notify();
                            });
                            window.focus(&content_focus, cx);
                            cx.stop_propagation();
                        }
                        "backspace" => {
                            let mut text = ws.read(cx).filter_of(key).to_owned();
                            text.pop();
                            ws.update(cx, |workspace, cx| {
                                workspace.set_filter(key, text);
                                cx.notify();
                            });
                        }
                        _ => {
                            // Printable text arrives through the IME/input handler
                            // (`EntityInputHandler::replace_text_in_range`), which
                            // covers both direct typing and IME composition.
                        }
                    }
                },
            )
            .child(
                div()
                    .flex_none()
                    .when(active, |label| {
                        label.text_color(rgb(crate::theme::accent()))
                    })
                    .child(crate::i18n::pick(lang, "搜索", "Search")),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .relative()
                    .h(px(18.0))
                    .px_2()
                    .flex()
                    .items_center()
                    .rounded_sm()
                    .bg(rgb(crate::theme::surface_2()))
                    .border_1()
                    .border_color(rgb(if active {
                        crate::theme::accent()
                    } else {
                        crate::theme::border()
                    }))
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_color(rgb(if has_filter || !preview.is_empty() {
                        crate::theme::text()
                    } else {
                        crate::theme::muted()
                    }))
                    .child(shown_text)
                    .child(crate::ime::input_overlay(vec![focus], view)),
            )
            .when(active || has_filter, |bar| {
                bar.child(
                    div()
                        .flex_none()
                        .text_size(px(10.5))
                        .child(show_count(lang, shown, total)),
                )
            })
            .when(active, |bar| {
                bar.child(
                    div()
                        .flex_none()
                        .text_size(px(10.5))
                        .child(crate::i18n::pick(
                            lang,
                            "Esc 清空并收起",
                            "Esc clears and closes",
                        )),
                )
            });
        bar.into_any_element()
    }

    /// Inline editor for one string: `Enter` writes it back, `Esc` closes it.
    fn string_edit_bar(
        &self,
        draft: &StringEditDraft,
        focus: FocusHandle,
        view: Entity<PaneView>,
    ) -> AnyElement {
        let lang = lang_of(&self.lang_cell);
        let ws = self.workspace.clone();
        let text = draft.text.clone();
        let preview = self.ime_preview(PaneEdit::StringEdit).unwrap_or("");
        let addr = draft.addr;
        div()
            .id("string-edit-bar")
            .test_support()
            .track_focus(&focus)
            .h(px(24.0))
            .px_2()
            .flex()
            .items_center()
            .gap_2()
            .bg(rgb(crate::theme::surface_1()))
            .border_b_1()
            .border_color(rgb(crate::theme::border_strong()))
            .text_size(px(11.5))
            .text_color(rgb(crate::theme::text()))
            .cursor_text()
            .on_mouse_down(MouseButton::Left, {
                let focus = focus.clone();
                move |_event, window, cx| {
                    window.focus(&focus, cx);
                    // The edit line is its own text field inside the searchable
                    // Strings pane; do not let the list root steal its focus.
                    cx.stop_propagation();
                }
            })
            .on_key_down(
                move |event: &gpui_kit::KeyDownEvent, _window, cx: &mut App| {
                    let mut text = ws
                        .read(cx)
                        .string_edit
                        .as_ref()
                        .map(|draft| draft.text.clone())
                        .unwrap_or_default();
                    match event.keystroke.key.as_str() {
                        "escape" => ws.update(cx, |workspace, cx| {
                            workspace.cancel_string_edit(cx);
                        }),
                        "enter" => ws.update(cx, |workspace, cx| {
                            workspace.commit_string_edit(cx);
                        }),
                        "backspace" => {
                            text.pop();
                            ws.update(cx, |workspace, cx| {
                                if let Some(draft) = workspace.string_edit.as_mut() {
                                    draft.text = text;
                                }
                                cx.notify();
                            });
                        }
                        // Printable text arrives through the IME/input handler.
                        _ => {}
                    }
                },
            )
            .child(crate::i18n::pick_owned(
                lang,
                format!("编辑字符串 {addr:016X}"),
                format!("Edit string {addr:016X}"),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .relative()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .font_family("Consolas")
                    .text_size(px(12.0))
                    .child(format!("{text}{preview}|"))
                    .child(crate::ime::input_overlay(vec![focus], view)),
            )
            .child(
                div()
                    .text_color(rgb(crate::theme::muted()))
                    .child(crate::i18n::pick(
                        lang,
                        "Enter 保存 · Esc 取消",
                        "Enter saves · Esc cancels",
                    )),
            )
            .into_any_element()
    }

    /// IDA's Imports table: Address, Ordinal, Name and Library columns above a
    /// selected row and a `Line N of M` footer. A single click selects (as in
    /// IDA); a double click opens the IAT slot in the listing and raises it.
    fn imports_pane(
        &self,
        rows: Arc<Vec<ImportRow>>,
        selected: Option<u64>,
        filter: String,
        search_active: bool,
        view: Entity<PaneView>,
    ) -> AnyElement {
        let lang = lang_of(&self.lang_cell);
        let mut visible: Vec<usize> = Vec::with_capacity(rows.len());
        for (index, row) in rows.iter().enumerate() {
            if import_row_matches(row, &filter) {
                visible.push(index);
            }
        }
        let visible = Arc::new(visible);
        let bar = self.filter_bar(
            "pane_imports",
            "list-imports",
            visible.len(),
            rows.len(),
            &filter,
            search_active,
            view,
        );
        let selected_position = selected
            .and_then(|address| {
                visible
                    .iter()
                    .position(|&index| rows[index].address == address)
            })
            .or_else(|| (!visible.is_empty()).then_some(0));
        let selected_address = selected_position.map(|position| rows[visible[position]].address);
        let line_number = selected_position.map_or(0, |position| position + 1);
        let footer_text = crate::i18n::pick_owned(
            lang,
            format!("行 {line_number} / {}", visible.len()),
            format!("Line {line_number} of {}", visible.len()),
        );
        let header = div()
            .id("imports-header")
            .test_support()
            .h(px(IMPORT_ROW_H))
            .px_2()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .bg(rgb(crate::theme::surface_1()))
            .border_b_1()
            .border_color(rgb(crate::theme::border()))
            .text_size(px(11.0))
            .text_color(rgb(crate::theme::muted()))
            .child(
                div()
                    .id("imports-header-address")
                    .test_support()
                    .aria_label(crate::i18n::pick(lang, "地址", "Address"))
                    .w(px(IMPORT_ADDR_W))
                    .flex_none()
                    .child(crate::i18n::pick(lang, "地址", "Address")),
            )
            .child(
                div()
                    .id("imports-header-ordinal")
                    .test_support()
                    .aria_label(crate::i18n::pick(lang, "序号", "Ordinal"))
                    .w(px(IMPORT_ORDINAL_W))
                    .flex_none()
                    .child(crate::i18n::pick(lang, "序号", "Ordinal")),
            )
            .child(
                div()
                    .id("imports-header-name")
                    .test_support()
                    .aria_label(crate::i18n::pick(lang, "名称", "Name"))
                    .w(px(IMPORT_NAME_W))
                    .flex_none()
                    .child(crate::i18n::pick(lang, "名称", "Name")),
            )
            .child(
                div()
                    .id("imports-header-library")
                    .test_support()
                    .aria_label(crate::i18n::pick(lang, "库", "Library"))
                    .flex_1()
                    .min_w_0()
                    .child(crate::i18n::pick(lang, "库", "Library")),
            );
        let body = if visible.is_empty() {
            let message = if rows.is_empty() {
                crate::i18n::pick_owned(
                    lang,
                    "导入：空（未打开工程或没有条目）",
                    "Imports: empty (no project open, or no entries)",
                )
            } else {
                crate::i18n::pick_owned(lang, "（过滤后没有匹配项）", "(no match for this filter)")
            };
            div()
                .size_full()
                .p_4()
                .text_size(px(12.5))
                .text_color(rgb(crate::theme::muted()))
                .child(message)
                .into_any_element()
        } else {
            let list_rows = rows.clone();
            let list_visible = visible.clone();
            let workspace = self.workspace.clone();
            let palette = crate::theme::palette();
            uniform_list(
                "list-imports-rows",
                visible.len(),
                move |range, _window, _cx| {
                    let mut out = Vec::with_capacity(range.len());
                    for slot in range {
                        let row = &list_rows[list_visible[slot]];
                        let address = row.address;
                        let (address_text, ordinal_text, name_text, library_text) =
                            import_cells(row);
                        let is_selected = Some(address) == selected_address;
                        let ws = workspace.clone();
                        out.push(
                            div()
                                .id(("import-row", slot))
                                .test_support()
                                .h(px(IMPORT_ROW_H))
                                .w(px(0.0))
                                .min_w_full()
                                .px_2()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .text_size(px(12.0))
                                .font_family("Consolas")
                                .line_height(px(18.0))
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .cursor_pointer()
                                .when(is_selected, |row| row.bg(rgb(palette.selection)))
                                .hover(move |style| {
                                    style.bg(rgb(selected_row_hover_background(
                                        palette,
                                        is_selected,
                                    )))
                                })
                                .on_mouse_down(MouseButton::Left, move |event, _window, cx| {
                                    let open = event.click_count >= 2;
                                    ws.update(cx, |workspace, cx| {
                                        workspace.imports_selected = Some(address);
                                        if open {
                                            workspace.focus_request = Some(Pane::View);
                                            workspace.jump_to(recraft_common::Address(address), cx);
                                        }
                                        cx.notify();
                                    });
                                })
                                .child(
                                    div()
                                        .w(px(IMPORT_ADDR_W))
                                        .flex_none()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            div()
                                                .w(px(12.0))
                                                .flex_none()
                                                .text_color(rgb(palette.success))
                                                .child("↘"),
                                        )
                                        .child(
                                            div()
                                                .id(("import-address", slot))
                                                .test_support()
                                                .aria_label(address_text.clone())
                                                .text_color(rgb(palette.muted))
                                                .child(address_text),
                                        ),
                                )
                                .child(
                                    div()
                                        .id(("import-ordinal", slot))
                                        .test_support()
                                        .aria_label(ordinal_text.clone())
                                        .w(px(IMPORT_ORDINAL_W))
                                        .flex_none()
                                        .text_color(rgb(palette.muted))
                                        .child(ordinal_text),
                                )
                                .child(
                                    div()
                                        .id(("import-name", slot))
                                        .test_support()
                                        .aria_label(name_text.clone())
                                        .w(px(IMPORT_NAME_W))
                                        .flex_none()
                                        .overflow_hidden()
                                        .child(name_text),
                                )
                                .child(
                                    div()
                                        .id(("import-library", slot))
                                        .test_support()
                                        .aria_label(library_text.clone())
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .text_color(rgb(palette.muted))
                                        .child(library_text),
                                ),
                        );
                    }
                    out
                },
            )
            .h_full()
            .w_full()
            .into_any_element()
        };
        let footer = div()
            .id("imports-line-count")
            .test_support()
            .aria_label(footer_text.clone())
            .h(px(20.0))
            .px_2()
            .flex()
            .items_center()
            .bg(rgb(crate::theme::surface_1()))
            .border_t_1()
            .border_color(rgb(crate::theme::border()))
            .text_size(px(11.0))
            .text_color(rgb(crate::theme::muted()))
            .child(footer_text);
        let content = div()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(bar)
            .child(header)
            .child(div().flex_1().min_h_0().child(body))
            .child(footer)
            .into_any_element();
        self.searchable("pane_imports", content)
    }

    /// IDA's Strings window (egui's `strings_list`): quick-search box, a column header,
    /// the rows, and the minimum-length controls with `行 N / 总数`.
    ///
    /// A click selects the row and syncs the disassembly cursor (egui's
    /// `SyncDisasm`); a double click also raises the listing tab, which is how
    /// IDA's Strings window opens a string.
    #[allow(clippy::too_many_arguments)]
    fn strings_pane(
        &self,
        rows: Arc<Vec<StringRow>>,
        selected: Option<u64>,
        min_len: usize,
        filter: String,
        search_active: bool,
        hide_header: bool,
        edit: Option<(StringEditDraft, FocusHandle)>,
        view: Entity<PaneView>,
    ) -> AnyElement {
        let lang = lang_of(&self.lang_cell);
        // The draft and its focus handle travel together; keep the pane's own handle
        // for the row menu when no edit bar is open.
        let (edit_draft, edit_focus) = match edit {
            Some((draft, focus)) => (Some(draft), focus),
            None => (None, self.focus.clone()),
        };
        let mut visible: Vec<usize> = Vec::with_capacity(rows.len());
        let needle = filter.to_lowercase();
        for (index, row) in rows.iter().enumerate() {
            if hide_header && row.segment.eq_ignore_ascii_case("HEADER") {
                continue;
            }
            if needle.is_empty() || row.text.to_lowercase().contains(&needle) {
                visible.push(index);
            }
        }
        let visible = Arc::new(visible);
        let bar = self.filter_bar(
            "pane_strings",
            "list-strings",
            visible.len(),
            rows.len(),
            &filter,
            search_active,
            view.clone(),
        );
        let edit_bar = edit_draft
            .as_ref()
            .map(|draft| self.string_edit_bar(draft, edit_focus.clone(), view));
        if rows.is_empty() {
            return self.searchable(
                "pane_strings",
                div()
                    .size_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(bar)
                    .children(edit_bar)
                    .child(
                        div()
                            .p_4()
                            .text_size(px(12.5))
                            .text_color(rgb(crate::theme::muted()))
                            .child(crate::i18n::pick(
                                lang,
                                "字符串：空（未打开工程或没有条目）",
                                "Strings: empty (no project or no entries)",
                            )),
                    )
                    .into_any_element(),
            );
        }

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .h(px(20.0))
            .px_2()
            .bg(rgb(crate::theme::surface_1()))
            .border_b_1()
            .border_color(rgb(crate::theme::border()))
            .text_size(px(11.0))
            .text_color(rgb(crate::theme::muted()))
            .child(
                div()
                    .w(px(STRING_ADDR_W))
                    .flex_none()
                    .child(crate::i18n::pick(lang, "地址", "Address")),
            )
            .child(
                div()
                    .w(px(STRING_LEN_W))
                    .flex_none()
                    .text_right()
                    .child(crate::i18n::pick(lang, "长度", "Length")),
            )
            .child(
                div()
                    .w(px(STRING_TYPE_W))
                    .flex_none()
                    .child(crate::i18n::pick(lang, "类型", "Type")),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(crate::i18n::pick(lang, "字符串", "String")),
            );

        let body = if visible.is_empty() {
            div()
                .size_full()
                .p_4()
                .text_size(px(12.0))
                .text_color(rgb(crate::theme::muted()))
                .child(crate::i18n::pick(
                    lang,
                    "（过滤后没有匹配项）",
                    "(no match for this filter)",
                ))
                .into_any_element()
        } else {
            let listing = crate::theme::listing();
            let list_rows = rows.clone();
            let list_visible = visible.clone();
            let ws = self.workspace.clone();
            div()
                .size_full()
                .min_w_0()
                .overflow_hidden()
                .child(
                    uniform_list(
                        "list-strings-rows",
                        visible.len(),
                        move |range, _window, _cx| {
                            let mut out = Vec::with_capacity(range.len());
                            for slot in range {
                                let row = &list_rows[list_visible[slot]];
                                let addr = row.addr;
                                let ws = ws.clone();
                                let menu_ws = ws.clone();
                                let edit_text = row.text.clone();
                                let overridden = row.overridden;
                                let menu_focus = edit_focus.clone();
                                let palette = crate::theme::palette();
                                let selected = selected == Some(addr);
                                let tip =
                                    format!("{} · {} bytes · enc {}", row.text, row.len, row.enc);
                                out.push(
                                    div()
                                        .id(("string-row", slot))
                                        .test_support()
                                        .h(px(20.0))
                                        .w(px(0.0))
                                        .min_w_full()
                                        .px_2()
                                        .flex()
                                        .flex_row()
                                        .gap_2()
                                        .items_center()
                                        .text_size(px(12.0))
                                        .font_family("Consolas")
                                        .line_height(px(18.0))
                                        .whitespace_nowrap()
                                        .when(selected, |row| row.bg(rgb(palette.selection)))
                                        // Hover must not replace the selected wash: while the
                                        // pointer stays on a freshly clicked row, the ordinary
                                        // hover background would make it look unselected.
                                        .hover(move |style| {
                                            style.bg(rgb(selected_row_hover_background(
                                                palette, selected,
                                            )))
                                        })
                                        .aria_selected(selected)
                                        .cursor_pointer()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            move |event, _window, cx| {
                                                let open = event.click_count >= 2;
                                                ws.update(cx, |workspace, cx| {
                                                    workspace.strings_selected = Some(addr);
                                                    if open {
                                                        // The listing shares this pane's tab strip, so
                                                        // opening the address has to raise that tab.
                                                        workspace.focus_request = Some(Pane::View);
                                                    }
                                                    workspace
                                                        .jump_to(recraft_common::Address(addr), cx);
                                                    cx.notify();
                                                });
                                            },
                                        )
                                        // Right-click mirrors egui's row menu: edit, hide,
                                        // and restore when the row carries an override.
                                        .context_menu(move |menu, _window, _cx| {
                                            let edit = {
                                                let ws = menu_ws.clone();
                                                let text = edit_text.clone();
                                                let focus = menu_focus.clone();
                                                PopupMenuItem::new(crate::i18n::pick(
                                                    lang, "编辑", "Edit",
                                                ))
                                                .on_click(move |_event, window, cx| {
                                                    ws.update(cx, |workspace, cx| {
                                                        workspace.open_string_edit(
                                                            addr,
                                                            text.clone(),
                                                            cx,
                                                        );
                                                    });
                                                    window.focus(&focus, cx);
                                                })
                                            };
                                            let hide = {
                                                let ws = menu_ws.clone();
                                                PopupMenuItem::new(crate::i18n::pick(
                                                    lang, "隐藏", "Hide",
                                                ))
                                                .on_click(move |_event, _window, cx| {
                                                    ws.update(cx, |workspace, cx| {
                                                        workspace.set_string_hidden(addr, true, cx);
                                                    });
                                                })
                                            };
                                            let mut menu = menu.item(edit);
                                            if overridden {
                                                let ws = menu_ws.clone();
                                                menu = menu.item(
                                                    PopupMenuItem::new(crate::i18n::pick(
                                                        lang, "恢复", "Restore",
                                                    ))
                                                    .on_click(move |_event, _window, cx| {
                                                        ws.update(cx, |workspace, cx| {
                                                            workspace
                                                                .set_string_hidden(addr, false, cx);
                                                        });
                                                    }),
                                                );
                                            }
                                            menu.item(hide)
                                        })
                                        .child(
                                            div()
                                                .id(("string-addr", slot))
                                                .test_support()
                                                .w(px(STRING_ADDR_W))
                                                .flex_none()
                                                .text_color(rgb(listing.addr))
                                                .child(row.address_text()),
                                        )
                                        .child(
                                            div()
                                                .id(("string-len", slot))
                                                .test_support()
                                                .w(px(STRING_LEN_W))
                                                .flex_none()
                                                .text_right()
                                                .text_color(rgb(listing.bytes))
                                                .child(format!("{:08X}", row.len)),
                                        )
                                        .child(
                                            div()
                                                .id(("string-kind", slot))
                                                .test_support()
                                                .w(px(STRING_TYPE_W))
                                                .flex_none()
                                                .text_color(rgb(listing.mnemonic))
                                                .child(row.encoding_text()),
                                        )
                                        .child(
                                            div()
                                                .id(("string-text", slot))
                                                .test_support()
                                                .flex_1()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .text_color(rgb(crate::theme::text()))
                                                .child(row.text.clone())
                                                .tooltip(move |window, cx| {
                                                    Tooltip::new(tip.clone()).build(window, cx)
                                                }),
                                        ),
                                );
                            }
                            out
                        },
                    )
                    .h_full()
                    .w_full(),
                )
                .into_any_element()
        };

        // egui's footer: `行 N / 总数`, then the Setup controls this UI keeps inline.
        let line = selected
            .and_then(|addr| visible.iter().position(|&index| rows[index].addr == addr))
            .map(|position| position + 1)
            .unwrap_or(1);
        let up = self.workspace.clone();
        let down = self.workspace.clone();
        let rebuild = self.workspace.clone();
        let header_toggle = self.workspace.clone();
        let footer = div()
            .h(px(24.0))
            .px_2()
            .flex()
            .items_center()
            .gap_2()
            .bg(rgb(crate::theme::surface_1()))
            .border_t_1()
            .border_color(rgb(crate::theme::border()))
            .text_size(px(11.0))
            .text_color(rgb(crate::theme::muted()))
            .child(format!(
                "{} {line} / {}",
                crate::i18n::pick(lang, "行", "Row"),
                visible.len()
            ))
            .child(div().flex_1())
            .child(crate::i18n::pick_owned(
                lang,
                format!("最小长度 {min_len}"),
                format!("Min length {min_len}"),
            ))
            .child(
                div()
                    .id("strings-minus")
                    .cursor_pointer()
                    .px_1()
                    .child("-")
                    .on_click(move |_e, _w, cx: &mut App| {
                        up.update(cx, |workspace, cx| {
                            let next = workspace.strings_min_len.saturating_sub(1);
                            workspace.rebuild_strings(next, cx);
                        });
                    }),
            )
            .child(
                div()
                    .id("strings-plus")
                    .cursor_pointer()
                    .px_1()
                    .child("+")
                    .on_click(move |_e, _w, cx: &mut App| {
                        down.update(cx, |workspace, cx| {
                            let next = workspace.strings_min_len + 1;
                            workspace.rebuild_strings(next, cx);
                        });
                    }),
            )
            .child(
                div()
                    .id("strings-rebuild")
                    .cursor_pointer()
                    .px_1()
                    .child(crate::i18n::pick(lang, "重建", "Rebuild"))
                    .on_click(move |_e, _w, cx: &mut App| {
                        rebuild.update(cx, |workspace, cx| {
                            let min = workspace.strings_min_len;
                            workspace.rebuild_strings(min, cx);
                        });
                    }),
            )
            .child(
                div()
                    .id("strings-hide-header")
                    .test_support()
                    .cursor_pointer()
                    .px_1()
                    .child(crate::i18n::pick(
                        lang,
                        if hide_header {
                            "☑ 隐藏表头"
                        } else {
                            "☐ 隐藏表头"
                        },
                        if hide_header {
                            "☑ Hide header"
                        } else {
                            "☐ Hide header"
                        },
                    ))
                    .on_click(move |_e, _w, cx: &mut App| {
                        header_toggle.update(cx, |workspace, cx| {
                            workspace.strings_hide_header = !workspace.strings_hide_header;
                            cx.notify();
                        });
                    }),
            );

        self.searchable(
            "pane_strings",
            div()
                .size_full()
                .min_w_0()
                .flex()
                .flex_col()
                .child(bar)
                .children(edit_bar)
                .child(header)
                .child(div().flex_1().min_h_0().child(body))
                .child(footer)
                .into_any_element(),
        )
    }
}

impl Render for PaneView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.kind == Pane::Ai && self.ai_caret_subscriptions.is_empty() {
            // The prompt's focus handle lives on the workspace, so watch window
            // activation and that handle's focus here. Losing activation stops and
            // hides the caret; coming back, or gaining focus, restarts the blink.
            let prompt_focus = self.workspace.read(cx).ai.focus.clone();
            let mut subscriptions =
                vec![cx.observe_window_activation(window, |pane, window, cx| {
                    if !window.is_window_active() {
                        pane.ai_caret.reset();
                        cx.notify();
                    } else {
                        let focused = pane.workspace.read(cx).ai.focus.is_focused(window);
                        if focused {
                            pane.wake_ai_caret(window, cx);
                        }
                    }
                })];
            subscriptions.push(cx.on_focus(&prompt_focus, window, |pane, window, cx| {
                pane.wake_ai_caret(window, cx);
            }));
            // Repaint without the caret as soon as focus leaves the prompt.
            subscriptions.push(cx.on_blur(&prompt_focus, window, |_pane, _window, cx| {
                cx.notify();
            }));
            self.ai_caret_subscriptions = subscriptions;
        }
        // The prompt's committed text lives in the workspace (asking clears it,
        // Analyze fills it). Adopt that text before painting, and drop a preview
        // if keyboard focus has left the field.
        if self.kind == Pane::Ai {
            let committed = self.workspace.read(cx).ai.input.clone();
            self.ai_input.sync(&committed);
            if self.ai_input.marked().is_some()
                && !self.workspace.read(cx).ai.focus.is_focused(window)
            {
                self.ai_input.unmark();
            }
        }
        // A composition belongs to the field that was focused when it started;
        // once focus moves elsewhere in the pane it must not leak into the next
        // editor that happens to be rendered.
        if self.ime_owner.is_some() && self.ime_target(window, cx) != self.ime_owner {
            self.ime_marked = None;
            self.ime_owner = None;
        }
        if self.kind == Pane::Functions {
            let workspace = self.workspace.read(cx);
            let cursor = workspace.function_cursor;
            if self.last_function_cursor != Some(cursor) {
                self.last_function_cursor = Some(cursor);
                if cursor < workspace.rows_for("pane_functions").len() {
                    self.functions_scroll
                        .scroll_to_item(cursor, gpui_kit::ScrollStrategy::Nearest);
                }
            }
        }
        let view = cx.entity();
        let ai_caret_visible = self.ai_caret.visible();
        let workspace = self.workspace.read(cx);
        let lang = workspace.lang;
        let search_active = self.search_focus.is_focused(window);
        let content: AnyElement = match self.kind {
            Pane::View if !workspace.has_session() => welcome(
                &self.workspace,
                &workspace.recent,
                workspace.lang,
                &self.shortcuts,
            )
            .into_any_element(),
            Pane::View => workspace.disasm.clone().into_any_element(),
            Pane::Functions if !workspace.has_session() => div()
                .size_full()
                .p_4()
                .text_size(px(12.5))
                .text_color(rgb(crate::theme::muted()))
                .child(crate::i18n::pick(
                    workspace.lang,
                    "还没有函数 —— 导入可执行文件后会自动分析。",
                    "No functions yet — importing an executable analyses it automatically.",
                ))
                .into_any_element(),
            Pane::Functions if workspace.functions.is_empty() && workspace.analysis_running() => {
                let text = crate::i18n::pick(
                    workspace.lang,
                    "正在分析… 请稍候。",
                    "Analysing… please wait.",
                );
                div()
                    .size_full()
                    .p_4()
                    .text_size(px(12.5))
                    .text_color(rgb(crate::theme::muted()))
                    .child(
                        div()
                            .id("functions-analysing")
                            .test_support()
                            .aria_label(text)
                            .child(text),
                    )
                    .into_any_element()
            }
            Pane::Functions => self.filtered_list(
                "pane_functions",
                "list-functions",
                Pane::Functions.title(lang),
                workspace.rows_for("pane_functions"),
                workspace.total_rows("pane_functions"),
                workspace.function_cursor,
                workspace.lang,
                workspace.filter_of("pane_functions").to_owned(),
                search_active,
                view.clone(),
            ),
            Pane::Xrefs => self.filtered_list(
                "pane_xrefs",
                "list-xrefs",
                Pane::Xrefs.title(lang),
                workspace.rows_for("pane_xrefs"),
                workspace.total_rows("pane_xrefs"),
                workspace.function_cursor,
                workspace.lang,
                workspace.filter_of("pane_xrefs").to_owned(),
                search_active,
                view.clone(),
            ),
            Pane::Names => self.filtered_list(
                "pane_names",
                "list-names",
                Pane::Names.title(lang),
                workspace.rows_for("pane_names"),
                workspace.total_rows("pane_names"),
                workspace.function_cursor,
                workspace.lang,
                workspace.filter_of("pane_names").to_owned(),
                search_active,
                view.clone(),
            ),
            Pane::Strings => self.strings_pane(
                workspace.strings_rows.clone(),
                workspace.strings_selected,
                workspace.strings_min_len,
                workspace.filter_of("pane_strings").to_owned(),
                search_active,
                workspace.strings_hide_header,
                workspace
                    .string_edit
                    .clone()
                    .map(|draft| (draft, workspace.string_edit_focus.clone())),
                view.clone(),
            ),
            Pane::Structs => {
                if let Some(draft) = workspace.struct_draft.clone() {
                    struct_form(
                        &draft,
                        self.focus.clone(),
                        lang,
                        self.workspace.clone(),
                        self.ime_preview(PaneEdit::Struct(draft.focus)),
                        view.clone(),
                    )
                } else {
                    let ws = self.workspace.clone();
                    div()
                        .size_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(div().flex_1().min_h_0().child(text_pane(
                            "pane-structs-lines",
                            crate::i18n::pick(lang, "结构体", "Structs"),
                            workspace.struct_rows(),
                            lang,
                            self.workspace.clone(),
                            false,
                        )))
                        .child(
                            div()
                                .h(px(24.0))
                                .px_2()
                                .flex()
                                .items_center()
                                .bg(rgb(crate::theme::surface_1()))
                                .text_size(px(11.0))
                                .text_color(rgb(crate::theme::accent()))
                                .child(
                                    div()
                                        .id("struct-new")
                                        .test_support()
                                        .cursor_pointer()
                                        .child(crate::i18n::pick(lang, "新建结构体", "New struct"))
                                        .on_click(move |_e, _w, cx: &mut gpui_kit::App| {
                                            ws.update(cx, |workspace, cx| {
                                                workspace.struct_draft = Some(
                                                    crate::workspace::StructDraft::with_defaults(),
                                                );
                                                cx.notify();
                                            });
                                        }),
                                ),
                        )
                        .into_any_element()
                }
            }
            Pane::Ai => ai_pane(
                &workspace.ai,
                &self.ai_copy,
                &self.ai_input,
                lang,
                workspace.has_session(),
                self.workspace.clone(),
                view.clone(),
                ai_caret_visible,
                window,
                self.ai_text_width(),
                &self.ai_input_scroll,
                &self.shortcuts,
            ),
            Pane::GraphOverview => crate::graph::pane(
                &workspace.graph,
                &workspace.graph_view,
                lang,
                self.workspace.clone(),
            ),
            Pane::Imports => self.imports_pane(
                workspace.import_rows.clone(),
                workspace.imports_selected,
                workspace.filter_of("pane_imports").to_owned(),
                search_active,
                view.clone(),
            ),
            Pane::Exports => self.filtered_list(
                "pane_exports",
                "list-exports",
                Pane::Exports.title(lang),
                workspace.rows_for("pane_exports"),
                workspace.total_rows("pane_exports"),
                workspace.function_cursor,
                workspace.lang,
                workspace.filter_of("pane_exports").to_owned(),
                search_active,
                view.clone(),
            ),
            Pane::Output => text_pane(
                "pane-output-lines",
                Pane::Output.title(lang),
                workspace.log_rows(lang),
                lang,
                self.workspace.clone(),
                false,
            ),
            Pane::Segments => self.filtered_list(
                "pane_segments",
                "list-segments",
                Pane::Segments.title(lang),
                workspace.rows_for("pane_segments"),
                workspace.total_rows("pane_segments"),
                workspace.function_cursor,
                workspace.lang,
                workspace.filter_of("pane_segments").to_owned(),
                search_active,
                view.clone(),
            ),
            Pane::Pseudo => workspace.pseudo_view.clone().into_any_element(),
            Pane::Hex => text_pane(
                "pane-hex-lines",
                Pane::Hex.title(lang),
                workspace.hex.clone(),
                lang,
                self.workspace.clone(),
                true,
            ),
        };
        content
    }
}

/// The start screen egui shows when no project is loaded: what the app is, the two
/// open paths, the recent list and the shortcut card.
fn welcome(
    workspace: &gpui_kit::Entity<crate::workspace::Workspace>,
    recent: &[std::path::PathBuf],
    lang: crate::i18n::Lang,
    shortcuts: &crate::shortcuts::SharedShortcuts,
) -> impl IntoElement {
    let pick = |zh: &'static str, en: &'static str| crate::i18n::pick(lang, zh, en);
    let bound = |action| crate::shortcuts::read(shortcuts).binding_label(action);
    let pseudo = bound(crate::shortcuts::ShortcutAction::PanePseudo);
    let toggle = bound(crate::shortcuts::ShortcutAction::ToggleDecompile);
    let goto = bound(crate::shortcuts::ShortcutAction::ListingGoto);
    let rename = bound(crate::shortcuts::ShortcutAction::Rename);
    let comment = bound(crate::shortcuts::ShortcutAction::ListingComment);
    let request = {
        let workspace = workspace.clone();
        move |wanted: crate::workspace::WelcomeRequest| {
            let workspace = workspace.clone();
            move |_event: &gpui_kit::ClickEvent,
                  _window: &mut gpui_kit::Window,
                  cx: &mut gpui_kit::App| {
                workspace.update(cx, |workspace, cx| {
                    workspace.pending_request = Some(wanted.clone());
                    cx.notify();
                });
            }
        }
    };
    div()
        .flex()
        .flex_col()
        .gap_3()
        .p_6()
        .child(
            div()
                .text_size(px(20.0))
                .text_color(rgb(crate::theme::text()))
                .child(pick(
                    "ReCraft —— 二进制逆向工作台",
                    "ReCraft — a binary reverse-engineering workbench",
                )),
        )
        .child(
            div()
                .text_size(px(12.0))
                .text_color(rgb(crate::theme::muted()))
                .child(pick(
                    "把 .rcraft 项目或 PE/ELF 二进制拖进窗口，或：",
                    "Drop a .rcraft project or a PE/ELF binary here, or:",
                )),
        )
        .child(
            div()
                .flex()
                .gap_2()
                .child(
                    div()
                        .id("welcome-import")
                        .test_support()
                        .px_3()
                        .py_1()
                        .rounded_sm()
                        .bg(rgb(crate::theme::accent()))
                        .text_color(rgb(crate::theme::surface_0()))
                        .cursor_pointer()
                        .child(pick("导入可执行文件…", "Import executable…"))
                        .on_click(request(crate::workspace::WelcomeRequest::ImportFile)),
                )
                .child(
                    div()
                        .id("welcome-open")
                        .test_support()
                        .px_3()
                        .py_1()
                        .rounded_sm()
                        .border_1()
                        .border_color(rgb(crate::theme::border()))
                        .text_color(rgb(crate::theme::text()))
                        .cursor_pointer()
                        .child(pick("打开项目…", "Open project…"))
                        .on_click(request(crate::workspace::WelcomeRequest::OpenProject)),
                ),
        )
        .child(
            div()
                .mt_2()
                .text_size(px(11.0))
                .text_color(rgb(crate::theme::muted()))
                .child(pick("最近打开", "Recently opened")),
        )
        .children(recent.iter().take(6).map(|path| {
            let label = path.display().to_string();
            div()
                .id(gpui_kit::ElementId::Name(
                    format!("welcome-recent-{label}").into(),
                ))
                .test_support()
                .px_2()
                .py_1()
                .rounded_sm()
                .border_1()
                .border_color(rgb(crate::theme::border()))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(crate::theme::surface_2())))
                .child(div().text_size(px(12.0)).child(label))
                .on_click(request(crate::workspace::WelcomeRequest::OpenRecent(
                    path.to_owned(),
                )))
        }))
        .children(recent.is_empty().then(|| {
            div()
                .px_2()
                .py_1()
                .text_size(px(11.0))
                .text_color(rgb(crate::theme::muted()))
                .child(pick(
                    "（导入一个文件后会出现在这里）",
                    "(opened files show up here)",
                ))
        }))
        .child(
            div()
                .mt_2()
                .text_size(px(11.0))
                .text_color(rgb(crate::theme::muted()))
                .child(crate::i18n::pick_owned(
                    lang,
                    format!(
                        "快捷键：{pseudo} 反编译 · {toggle} 切换视图 · {goto} 跳转 · {rename} 改名 · {comment} 注释"
                    ),
                    format!(
                        "Keys: {pseudo} decompile · {toggle} switch view · {goto} goto · {rename} rename · {comment} comment"
                    ),
                )),
        )
}

/// Functions column geometry, in unscaled pixels at 100% zoom. IDA 8.3's
/// Functions window keeps fixed column widths (Function name 257, Segment 79,
/// Length 79 at the font used for the comparison); its Start column is 143
/// wide because it shows the full address. ReCraft's Offset column shows the
/// in-segment offset, so it gets its own compact fixed width. The sum of all
/// columns, gaps and padding is what the horizontal scroll can reach.
const FUNCTION_NAME_W: f32 = 257.0;
const FUNCTION_SEG_W: f32 = 79.0;
const FUNCTION_OFFSET_W: f32 = 80.0;
const FUNCTION_LENGTH_W: f32 = 79.0;
const FUNCTION_COLUMN_GAP: f32 = 8.0;
const FUNCTION_ROW_PAD_X: f32 = 8.0;
const FUNCTION_ROW_H: f32 = 20.0;
/// IDA's horizontal scrollbar occupies its own strip under the rows (17 px in
/// the probe); the toolbar-density version keeps the same 16 px band.
const FUNCTION_HSCROLL_H: f32 = 16.0;

fn functions_content_width() -> Pixels {
    px(FUNCTION_ROW_PAD_X * 2.0
        + FUNCTION_NAME_W
        + FUNCTION_SEG_W
        + FUNCTION_OFFSET_W
        + FUNCTION_LENGTH_W
        + FUNCTION_COLUMN_GAP * 3.0)
}

/// A clickable address list (functions, names, strings, segments).
///
/// `uniform_list` is the framework's virtualized list: it only builds the
/// visible rows, so a 3.5k-string sample costs the same as a 20-row one.
///
/// IDA's function window: a column header (name / segment / offset / length), the
/// rows, and a `行 N / 总数` footer. The row text is `name seg+off len`.
///
/// The columns keep fixed widths, like IDA's list viewer: shrinking the pane
/// clips the right-hand columns first, and the horizontal scrollbar reaches
/// them. The function-name column is never the one that gives up its width.
/// The header sits above the scrolled `uniform_list` and follows the list's
/// horizontal offset on every frame.
fn functions_list(
    empty: &'static str,
    rows: Arc<Vec<(u64, String)>>,
    total: usize,
    cursor: usize,
    lang: crate::i18n::Lang,
    workspace: Entity<Workspace>,
    scroll: UniformListScrollHandle,
) -> AnyElement {
    let gap = px(FUNCTION_COLUMN_GAP);
    let pad_x = px(FUNCTION_ROW_PAD_X);
    let content_width = functions_content_width();
    // `cursor` may be `NO_FUNCTION_ROW` (usize::MAX) when the listing anchor is
    // not inside a listed function, or may fall past a freshly narrowed filter.
    let has_selection = cursor < rows.len();
    // The handle reports the offset from the last painted frame. Rows and the
    // header therefore move together on the first frame that uses a new offset.
    let header_offset_x = if rows.is_empty() {
        Pixels::ZERO
    } else {
        scroll.offset().x
    };
    let header = div()
        .flex_none()
        .w_full()
        .min_w_0()
        .h(px(FUNCTION_ROW_H))
        .overflow_hidden()
        .bg(rgb(crate::theme::surface_1()))
        .border_b_1()
        .border_color(rgb(crate::theme::border()))
        .child(
            div()
                .id("functions-header")
                .h_full()
                .w(content_width)
                .flex()
                .flex_row()
                .items_center()
                .gap(gap)
                .px(pad_x)
                .relative()
                .left(header_offset_x)
                .text_size(px(11.0))
                .text_color(rgb(crate::theme::muted()))
                .child(
                    div()
                        .id("functions-header-name")
                        .test_support()
                        .w(px(FUNCTION_NAME_W))
                        .flex_none()
                        .overflow_hidden()
                        .child(crate::i18n::pick(lang, "函数名", "Function")),
                )
                .child(
                    div()
                        .id("functions-header-segment")
                        .test_support()
                        .w(px(FUNCTION_SEG_W))
                        .flex_none()
                        .child(crate::i18n::pick(lang, "段", "Segment")),
                )
                .child(
                    div()
                        .id("functions-header-offset")
                        .test_support()
                        .w(px(FUNCTION_OFFSET_W))
                        .flex_none()
                        .text_right()
                        .child(crate::i18n::pick(lang, "偏移", "Offset")),
                )
                .child(
                    div()
                        .id("functions-header-length")
                        .test_support()
                        .w(px(FUNCTION_LENGTH_W))
                        .flex_none()
                        .text_right()
                        .child(crate::i18n::pick(lang, "长度", "Length")),
                ),
        );
    let body = if rows.is_empty() {
        div()
            .size_full()
            .p_4()
            .text_size(px(12.5))
            .text_color(rgb(crate::theme::muted()))
            .child(crate::i18n::pick_owned(
                lang,
                format!("{empty}：空（未打开工程或没有条目）"),
                format!("{empty}: empty (no project open, or no entries)"),
            ))
            .into_any_element()
    } else {
        let list_scroll = scroll.clone();
        div()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div().flex_1().min_h_0().w_full().child(
                    uniform_list(
                        "list-functions-rows",
                        rows.len(),
                        move |range, _window, _cx| {
                            let mut out = Vec::with_capacity(range.len());
                            for ix in range {
                                let (addr, text) = &rows[ix];
                                let addr = *addr;
                                let (label, segment, offset, length) = split_function_row(text);
                                let ws = workspace.clone();
                                let selected = ix == cursor;
                                let palette = crate::theme::palette();
                                out.push(
                                    div()
                                        .id(("function-row", ix))
                                        .test_support()
                                        .h(px(FUNCTION_ROW_H))
                                        .w(content_width)
                                        .min_w_full()
                                        .px(pad_x)
                                        .flex()
                                        .flex_row()
                                        .gap(gap)
                                        .items_center()
                                        .text_size(px(12.0))
                                        .font_family("Consolas")
                                        .line_height(px(18.0))
                                        .whitespace_nowrap()
                                        .text_color(rgb(crate::theme::text()))
                                        .when(selected, |row| {
                                            row.bg(rgb(palette.selection))
                                                .text_color(rgb(crate::theme::text()))
                                        })
                                        // Hover must not replace the selected wash: while the
                                        // pointer stayed on a freshly clicked row, the hover
                                        // style painted over `selection` and made the row
                                        // look unselected until the pointer moved away.
                                        .hover(move |style| {
                                            style.bg(rgb(selected_row_hover_background(
                                                palette, selected,
                                            )))
                                        })
                                        .aria_selected(selected)
                                        .cursor_pointer()
                                        // Like the listing, take selection on mouse-down rather
                                        // than waiting for mouse-up (`on_click`), so the row
                                        // highlights the instant it is pressed.
                                        .on_mouse_down(MouseButton::Left, move |_, _window, cx| {
                                            crate::shell::note_click();
                                            ws.update(cx, |workspace, cx| {
                                                workspace.function_cursor = ix;
                                                workspace.focus_request = Some(Pane::View);
                                                workspace
                                                    .jump_to(recraft_common::Address(addr), cx);
                                                cx.notify();
                                            });
                                        })
                                        .child(
                                            div()
                                                .id(("function-name", ix))
                                                .test_support()
                                                .w(px(FUNCTION_NAME_W))
                                                .flex_none()
                                                .overflow_hidden()
                                                .child(label),
                                        )
                                        .child(
                                            div()
                                                .id(("function-segment", ix))
                                                .test_support()
                                                .w(px(FUNCTION_SEG_W))
                                                .flex_none()
                                                .text_color(rgb(crate::theme::muted()))
                                                .child(segment),
                                        )
                                        .child(
                                            div()
                                                .id(("function-offset", ix))
                                                .test_support()
                                                .w(px(FUNCTION_OFFSET_W))
                                                .flex_none()
                                                .text_right()
                                                .text_color(rgb(crate::theme::muted()))
                                                .child(offset),
                                        )
                                        .child(
                                            div()
                                                .id(("function-length", ix))
                                                .test_support()
                                                .w(px(FUNCTION_LENGTH_W))
                                                .flex_none()
                                                .text_right()
                                                .child(length),
                                        ),
                                );
                            }
                            out
                        },
                    )
                    // IDA's rows scroll on both axes: the fixed-width columns
                    // keep their widths and the list pans sideways rather
                    // than squeezing the name column to make them fit.
                    .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
                    .track_scroll(&list_scroll)
                    .h_full()
                    .w_full(),
                ),
            )
            .child(
                // A dedicated strip under the rows, like IDA's list viewer; the
                // overlay variant would sit on top of the last visible row.
                div()
                    .relative()
                    .flex_none()
                    .w_full()
                    .h(px(FUNCTION_HSCROLL_H))
                    .child(
                        Scrollbar::horizontal(&scroll)
                            .id("functions-horizontal-scrollbar")
                            .mode(ScrollbarMode::Always)
                            .viewport_from_layout(),
                    ),
            )
            .into_any_element()
    };
    let shown = if total == 0 || !has_selection {
        0
    } else {
        cursor + 1
    };
    div()
        .size_full()
        .min_w_0()
        .flex()
        .flex_col()
        .child(header)
        .child(div().flex_1().min_h_0().child(body))
        .child(
            div()
                .h(px(20.0))
                .px_2()
                .flex()
                .items_center()
                .bg(rgb(crate::theme::surface_1()))
                .border_t_1()
                .border_color(rgb(crate::theme::border()))
                .text_size(px(11.0))
                .text_color(rgb(crate::theme::muted()))
                .child(format!(
                    "{} {shown} / {total}",
                    crate::i18n::pick(lang, "行", "Row")
                )),
        )
        .into_any_element()
}

/// Hover wash for a selectable list row. A selected row keeps its selection colour
/// while the pointer is over it; only unselected rows get the ordinary hover surface.
fn selected_row_hover_background(palette: crate::theme::Palette, selected: bool) -> u32 {
    if selected {
        palette.selection
    } else {
        palette.surface_2
    }
}

/// Split `name seg+off len` back into its four display columns.
fn split_function_row(text: &str) -> (String, String, String, String) {
    let mut parts = text.rsplitn(3, ' ');
    let length = parts.next().unwrap_or_default().to_owned();
    let middle = parts.next().unwrap_or_default();
    let label = parts.next().unwrap_or_default().to_owned();
    let (segment, offset) = middle
        .rsplit_once('+')
        .map(|(segment, offset)| (segment.to_owned(), offset.to_owned()))
        .unwrap_or_else(|| (middle.to_owned(), String::new()));
    (label, segment, offset, length)
}
/// IDA's Library column shows the module without its `.dll` suffix.
fn import_library_label(library: &str) -> &str {
    let bytes = library.as_bytes();
    if bytes.len() > 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".dll") {
        &library[..library.len() - 4]
    } else {
        library
    }
}

/// The four IDA Imports columns for one row. A named import leaves Ordinal
/// blank (PE's hint ordinal is not a real ordinal import); an ordinal-only
/// import leaves Name blank and shows the number.
fn import_cells(row: &ImportRow) -> (String, String, String, String) {
    let address = format!("{:016X}", row.address);
    let ordinal = if row.name.is_some() {
        String::new()
    } else {
        row.ordinal
            .map(|ordinal| ordinal.to_string())
            .unwrap_or_default()
    };
    let name = row.name.clone().unwrap_or_default();
    let library = import_library_label(&row.library).to_owned();
    (address, ordinal, name, library)
}

fn import_row_matches(row: &ImportRow, filter: &str) -> bool {
    if filter.is_empty() {
        return true;
    }
    let needle = filter.to_lowercase();
    let (address, ordinal, name, library) = import_cells(row);
    [
        address,
        format!("{:#x}", row.address),
        ordinal.clone(),
        format!("#{ordinal}"),
        name.clone(),
        library,
        row.library.clone(),
        format!("{}!{}", row.library, name),
    ]
    .iter()
    .any(|text| text.to_lowercase().contains(&needle))
}

#[allow(clippy::too_many_arguments)]
fn list_pane(
    id: &'static str,
    empty: &'static str,
    rows: Arc<Vec<(u64, String)>>,
    total: usize,
    cursor: usize,
    lang: crate::i18n::Lang,
    workspace: Entity<Workspace>,
    functions_scroll: &UniformListScrollHandle,
) -> AnyElement {
    if id == "list-functions" {
        return functions_list(
            empty,
            rows,
            total,
            cursor,
            lang,
            workspace,
            functions_scroll.clone(),
        );
    }
    // IDA's function window has no address column: name/segment/offset/length.
    let show_addr = id != "list-functions";
    if rows.is_empty() {
        return div()
            .size_full()
            .p_4()
            .text_size(px(12.5))
            .text_color(rgb(crate::theme::muted()))
            .child(crate::i18n::pick_owned(
                lang,
                format!("{empty}：空（未打开工程或没有条目）"),
                format!("{empty}: empty (no project open, or no entries)"),
            ))
            .into_any_element();
    }
    let colors = row_colors(crate::theme::palette());
    div()
        .size_full()
        // Flex children default to `min-width: auto`, so without this the list
        // refuses to shrink and paint over the neighbouring pane.
        .min_w_0()
        .overflow_hidden()
        .child(
            uniform_list(id, rows.len(), move |range, _window, _cx| {
                let mut out = Vec::with_capacity(range.len());
                for ix in range {
                    let (addr, text) = &rows[ix];
                    let addr = *addr;
                    let ws = workspace.clone();
                    out.push(
                        div()
                            .id(("list-row", ix))
                            .test_support()
                            .h(px(20.0))
                            // `w(0) + min_w_full`: fill the list without letting the
                            // content's intrinsic width set it.
                            .w(px(0.0))
                            .min_w_full()
                            .px_2()
                            .flex()
                            .flex_row()
                            .gap_3()
                            .items_center()
                            .text_size(px(12.0))
                            .font_family("Consolas")
                            .line_height(px(18.0))
                            .whitespace_nowrap()
                            .text_color(rgb(colors.text))
                            .hover(|style| style.bg(rgb(crate::theme::surface_2())))
                            .cursor_pointer()
                            .on_click(move |_, _window, cx| {
                                ws.update(cx, |workspace, cx| {
                                    workspace.jump_to(recraft_common::Address(addr), cx);
                                    // The Imports/Exports/Names/Segments tabs share the
                                    // centre tab strip with the listing. Without raising
                                    // it, the click updates the hidden listing and looks
                                    // like it did nothing.
                                    workspace.focus_request = Some(Pane::View);
                                    cx.notify();
                                });
                            })
                            .when(show_addr, |row| {
                                row.child(
                                    div()
                                        .w(px(132.0))
                                        .flex_none()
                                        .text_color(rgb(colors.addr))
                                        .child(format!("{addr:016X}")),
                                )
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .child(text.clone()),
                            ),
                    );
                }
                out
            })
            .h_full()
            .w_full(),
        )
        .into_any_element()
}

/// Colours for the plain data rows shared by the Hex, Imports, Exports and
/// Output panes. Both come from the active palette: the dark listing's pale
/// greys used to be hard-coded here and nearly vanished on the default light
/// theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RowColors {
    text: u32,
    addr: u32,
}

fn row_colors(palette: crate::theme::Palette) -> RowColors {
    RowColors {
        text: palette.text,
        addr: palette.muted,
    }
}

/// Full-width monospace text rows without an address column. `follow_rows`
/// must be true only when the row key is a real code address (the hex dump):
/// output rows are keyed by log index and struct rows by struct size or field
/// offset, so following those keys would jump to a tiny bogus address.
fn text_pane(
    id: &'static str,
    empty: &'static str,
    rows: Arc<Vec<(u64, String)>>,
    lang: crate::i18n::Lang,
    workspace: Entity<Workspace>,
    follow_rows: bool,
) -> AnyElement {
    if rows.is_empty() {
        return div()
            .size_full()
            .p_4()
            .text_size(px(12.5))
            .text_color(rgb(crate::theme::muted()))
            .child(crate::i18n::pick_owned(
                lang,
                format!("{empty}：空（未打开工程或没有内容）"),
                format!("{empty}: empty (no project open, or nothing to show)"),
            ))
            .into_any_element();
    }
    let colors = row_colors(crate::theme::palette());
    div()
        .size_full()
        .min_w_0()
        .overflow_hidden()
        .child(
            uniform_list(id, rows.len(), move |range, _window, _cx| {
                let mut out = Vec::with_capacity(range.len());
                for ix in range {
                    let (addr, text) = &rows[ix];
                    let addr = *addr;
                    let row = div()
                        .id(("text-row", ix))
                        .test_support()
                        .h(px(17.0))
                        .w(px(0.0))
                        .min_w_full()
                        .px_2()
                        .text_size(px(12.5))
                        .line_height(px(17.0))
                        .font_family("Consolas")
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_color(rgb(colors.text))
                        .hover(|style| style.bg(rgb(crate::theme::surface_2())));
                    let row = if follow_rows {
                        let ws = workspace.clone();
                        row.cursor_pointer().on_click(move |_, _window, cx| {
                            ws.update(cx, |workspace, cx| {
                                workspace.jump_to(recraft_common::Address(addr), cx);
                                workspace.focus_request = Some(Pane::View);
                                cx.notify();
                            });
                        })
                    } else {
                        row
                    };
                    out.push(row.child(text.clone()));
                }
                out
            })
            .h_full()
            .w_full(),
        )
        .into_any_element()
}

/// A flat chip in the MCP panel, in the same style as the AI pane's toolbar.
fn mcp_button(
    id: &'static str,
    label: String,
    enabled: bool,
    primary: bool,
    on_click: impl Fn(&mut gpui_kit::App) + 'static,
) -> AnyElement {
    let fg = if !enabled {
        crate::theme::muted()
    } else if primary {
        crate::theme::surface_1()
    } else {
        crate::theme::text()
    };
    div()
        .id(id)
        .test_support()
        .px_2()
        .h(px(22.0))
        .flex()
        .items_center()
        .rounded_sm()
        .text_size(px(11.0))
        .bg(rgb(if primary && enabled {
            crate::theme::accent()
        } else {
            crate::theme::surface_2()
        }))
        .text_color(rgb(fg))
        .when(enabled, move |this| {
            this.cursor_pointer()
                .on_click(move |_e, _w, cx| on_click(cx))
        })
        .child(label)
        .into_any_element()
}

/// `☑` / `☐` toggle row (the egui panel's checkbox), clickable as a whole line.
fn mcp_toggle(
    id: &'static str,
    label: String,
    checked: bool,
    on_click: impl Fn(&mut gpui_kit::App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .test_support()
        .flex()
        .items_center()
        .gap_1()
        .cursor_pointer()
        .text_color(rgb(crate::theme::text()))
        .child(
            div()
                .w(px(14.0))
                .text_color(rgb(if checked {
                    crate::theme::accent()
                } else {
                    crate::theme::muted()
                }))
                .child(if checked { "☑" } else { "☐" }),
        )
        .child(label)
        .on_click(move |_e, _w, cx| on_click(cx))
        .into_any_element()
}

/// `◉` / `○` transport radio (the egui panel's `radio_value`).
fn mcp_radio(
    id: &'static str,
    label: String,
    selected: bool,
    on_click: impl Fn(&mut gpui_kit::App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .test_support()
        .flex()
        .items_center()
        .gap_1()
        .cursor_pointer()
        .text_color(rgb(if selected {
            crate::theme::accent()
        } else {
            crate::theme::text()
        }))
        .child(if selected { "◉" } else { "○" })
        .child(label)
        .on_click(move |_e, _w, cx| on_click(cx))
        .into_any_element()
}

/// A verbatim block: the client entry and the `opencode mcp add` command.
fn mcp_code_block(text: String) -> AnyElement {
    div()
        .w_full()
        .min_w_0()
        .bg(rgb(crate::theme::surface_1()))
        .border_1()
        .border_color(rgb(crate::theme::border()))
        .rounded_sm()
        .p_2()
        .font_family("Consolas")
        .text_size(px(10.5))
        .text_color(rgb(crate::theme::text()))
        .child(text)
        .into_any_element()
}

/// A section heading (egui's `ui.strong`).
fn mcp_section(title: String) -> AnyElement {
    div()
        .pt_1()
        .font_weight(gpui_kit::FontWeight::BOLD)
        .text_color(rgb(crate::theme::text()))
        .child(title)
        .into_any_element()
}

/// One span of the hand-drawn port field: digits, an optional selection wash
/// and the caret bar at its right edge.
fn mcp_port_piece(piece: &crate::port_input::Piece) -> AnyElement {
    let mut span = div()
        .relative()
        .h(px(16.0))
        .flex()
        .items_center()
        .whitespace_nowrap()
        .child(piece.text.clone());
    if piece.selected {
        span = span.bg(rgb(crate::theme::selection()));
    }
    if piece.caret {
        span = span.child(
            div()
                .absolute()
                .top(px(1.0))
                .bottom(px(1.0))
                .right(px(-0.75))
                .w(px(1.5))
                .bg(rgb(crate::theme::text())),
        );
    }
    span.into_any_element()
}

/// Width of one Consolas digit at the port field's 11.5 px text size; clicking
/// uses it to turn the pointer x into a caret index.
fn mcp_port_char_width(window: &mut Window) -> f32 {
    let font = gpui_kit::Font {
        family: "Consolas".into(),
        ..Default::default()
    };
    let run = gpui_kit::TextRun {
        len: 1,
        font,
        color: gpui_kit::hsla(0.0, 0.0, 0.0, 1.0),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let width = window
        .text_system()
        .layout_line("0", px(11.5), std::slice::from_ref(&run), None)
        .width
        .as_f32();
    if width.is_finite() && width > 0.0 {
        width
    } else {
        px(11.5).as_f32() * 0.55
    }
}

/// The caret boundary nearest the pointer (clamped to the bit of text drawn).
fn mcp_port_index_at(
    window: &mut Window,
    x: Pixels,
    text_left: Option<Pixels>,
    len: usize,
) -> usize {
    let char_width = mcp_port_char_width(window).max(1.0);
    let left = text_left.unwrap_or(x);
    let offset = (x - left).as_f32().max(0.0);
    ((offset / char_width).round() as usize).min(len)
}

/// The port field: editable digits with a caret, selection, mouse editing and
/// the platform text/IME handler while the standard port is unpinned.
fn mcp_port_field(
    focus: FocusHandle,
    value: String,
    editable: bool,
    view: Entity<crate::mcp_panel::McpPanel>,
    port: &crate::port_input::PortInput,
) -> AnyElement {
    let ime_focus = focus.clone();
    let field = div()
        .id("mcp-port")
        .test_support()
        .w(px(64.0))
        .h(px(22.0))
        .px_2()
        .flex()
        .items_center()
        .rounded_sm()
        .font_family("Consolas")
        .bg(rgb(if editable {
            crate::theme::surface_2()
        } else {
            crate::theme::surface_1()
        }))
        .border_1()
        .border_color(rgb(if editable {
            crate::theme::border_strong()
        } else {
            crate::theme::border()
        }))
        .text_color(rgb(if editable {
            crate::theme::text()
        } else {
            crate::theme::muted()
        }))
        .track_focus(&focus);
    if !editable {
        return field
            .child(mcp_port_piece(&crate::port_input::Piece {
                text: value,
                selected: false,
                caret: false,
            }))
            .into_any_element();
    }

    let text_bounds: Rc<Cell<Option<Pixels>>> = Rc::new(Cell::new(None));
    let bounds_sink = text_bounds.clone();
    let down_bounds = text_bounds.clone();
    let drag_bounds = text_bounds;
    let len = port.text().len();
    let pieces = port.pieces(true);
    let down_view = view.clone();
    let drag_view = view.clone();
    let up_view = view.clone();
    let key_view = view.clone();
    let overlay_view = view;
    let down_focus = focus;
    field
        .cursor_text()
        .relative()
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            window.focus(&down_focus, cx);
            let index = mcp_port_index_at(window, event.position.x, down_bounds.get(), len);
            let shift = event.modifiers.shift;
            let click_count = event.click_count;
            down_view.update(cx, |panel, cx| {
                panel.port_pointer_down(index, shift, click_count, cx);
            });
            cx.stop_propagation();
        })
        .on_mouse_move(move |event, window, cx| {
            if event.pressed_button != Some(MouseButton::Left) {
                return;
            }
            let index = mcp_port_index_at(window, event.position.x, drag_bounds.get(), len);
            drag_view.update(cx, |panel, cx| panel.port_pointer_move(index, cx));
        })
        .on_mouse_up(MouseButton::Left, move |_event, _window, cx| {
            up_view.update(cx, |panel, _cx| panel.port_pointer_up());
        })
        .on_key_down(
            move |event: &gpui_kit::KeyDownEvent, _window, cx: &mut gpui_kit::App| {
                let handled = key_view.update(cx, |panel, cx| panel.port_key_down(event, cx));
                if handled {
                    cx.stop_propagation();
                }
            },
        )
        .child(
            div()
                .relative()
                .flex()
                .items_center()
                .whitespace_nowrap()
                .on_prepaint(move |bounds, _, _| {
                    bounds_sink.set(Some(bounds.origin.x));
                })
                .children(pieces.iter().map(mcp_port_piece)),
        )
        .child(crate::ime::input_overlay(vec![ime_focus], overlay_view))
        .into_any_element()
}

/// The MCP panel, aligned with the egui panel's `mcp_panel_ui`: the hosted server, the
/// OpenCode client entry and the tool catalog. It is rendered by [`crate::mcp_panel::McpPanel`],
/// which lives in its own window (egui opens the same panel with `egui::Window`).
pub(crate) fn mcp_panel_body(
    state: &crate::workspace::McpState,
    snippet: String,
    command: String,
    lang: crate::i18n::Lang,
    workspace: Entity<Workspace>,
    view: Entity<crate::mcp_panel::McpPanel>,
    port: &crate::port_input::PortInput,
) -> AnyElement {
    use crate::mcp::Transport;

    let t = |zh: &'static str, en: &'static str| crate::i18n::pick(lang, zh, en);
    let settings = &state.settings;
    let running = state.running;
    let pinned = settings.standard_port;
    let hint = |text: String| {
        div()
            .text_size(px(10.5))
            .text_color(rgb(crate::theme::muted()))
            .child(text)
            .into_any_element()
    };

    // --- 服务器 -------------------------------------------------------------
    let start_ws = workspace.clone();
    let stop_ws = workspace.clone();
    let start_stop = if running {
        mcp_button(
            "mcp-stop",
            t("停止服务器", "Stop server").to_owned(),
            true,
            false,
            move |cx| stop_ws.update(cx, |workspace, cx| workspace.mcp_stop(cx)),
        )
    } else {
        mcp_button(
            "mcp-start",
            t("启动服务器", "Start server").to_owned(),
            true,
            true,
            move |cx| start_ws.update(cx, |workspace, cx| workspace.mcp_start(cx)),
        )
    };
    let status = if running {
        format!("{} {}", t("正在运行：", "Running:"), state.endpoint)
    } else {
        state.status.text(lang)
    };
    // A running server still has something to say (the token was rotated, …): its status
    // is then a warning rather than the "listening on" line printed at start.
    let status_note = (running
        && !matches!(state.status, crate::workspace::McpStatus::Listening(_)))
    .then(|| state.status.text(lang));

    let standard_ws = workspace.clone();
    let standard_toggle = mcp_toggle(
        "mcp-standard-port",
        t("使用标准端口", "Use the standard port").to_owned(),
        pinned,
        move |cx| {
            standard_ws.update(cx, |workspace, cx| {
                workspace.mcp_set_standard_port(!pinned, cx);
            })
        },
    );
    let auto_ws = workspace.clone();
    let auto_start = settings.auto_start;
    let auto_toggle = mcp_toggle(
        "mcp-auto-start",
        t("随 ReCraft 启动", "Start with ReCraft").to_owned(),
        auto_start,
        move |cx| {
            auto_ws.update(cx, |workspace, cx| {
                workspace.mcp_set_auto_start(!auto_start, cx);
            })
        },
    );
    let port_value = if pinned {
        settings.effective_port().to_string()
    } else {
        state.port_text.clone()
    };
    let port_row = div()
        .flex()
        .items_center()
        .flex_wrap()
        .gap_2()
        .child(
            div()
                .w(px(52.0))
                .text_color(rgb(crate::theme::muted()))
                .child(t("端口", "Port")),
        )
        .child(mcp_port_field(
            state.port_focus.clone(),
            port_value,
            !pinned,
            view,
            port,
        ))
        .child(standard_toggle)
        .child(auto_toggle);

    let copy_token = settings.token.clone();
    let token_value = settings.token.clone();
    let copy_token_ws = workspace.clone();
    let copy_token_button = mcp_button(
        "mcp-copy-token",
        t("复制", "Copy").to_owned(),
        true,
        false,
        move |cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(copy_token.clone()));
            copy_token_ws.update(cx, |workspace, cx| {
                workspace.push_log(
                    "已复制 MCP 令牌".to_owned(),
                    "Copied the MCP token".to_owned(),
                );
                cx.notify();
            });
        },
    );
    let new_token_ws = workspace.clone();
    let new_token_button = mcp_button(
        "mcp-new-token",
        t("重新生成", "New token").to_owned(),
        true,
        false,
        move |cx| new_token_ws.update(cx, |workspace, cx| workspace.mcp_new_token(cx)),
    );

    let read_only_on = settings.read_only;
    let write_on = !read_only_on;
    let read_only_ws = workspace.clone();
    let read_only_toggle = mcp_toggle(
        "mcp-read-only",
        t("只读模式（禁用写工具）", "Read-only (disable write tools)").to_owned(),
        read_only_on,
        move |cx| {
            read_only_ws.update(cx, |workspace, cx| {
                workspace.mcp_set_read_only(!read_only_on, cx);
            })
        },
    );

    // --- OpenCode 配置 ------------------------------------------------------
    let http_ws = workspace.clone();
    let http_radio = mcp_radio(
        "mcp-transport-http",
        t("本地 HTTP", "Local HTTP").to_owned(),
        settings.transport == Transport::Http,
        move |cx| {
            http_ws.update(cx, |workspace, cx| {
                workspace.mcp_set_transport(Transport::Http, cx);
            })
        },
    );
    let stdio_ws = workspace.clone();
    let stdio_radio = mcp_radio(
        "mcp-transport-stdio",
        t("标准输入/输出", "Standard input/output").to_owned(),
        settings.transport == Transport::Stdio,
        move |cx| {
            stdio_ws.update(cx, |workspace, cx| {
                workspace.mcp_set_transport(Transport::Stdio, cx);
            })
        },
    );
    let copy_snippet = snippet.clone();
    let copy_snippet_ws = workspace.clone();
    let copy_snippet_button = mcp_button(
        "mcp-copy-config",
        t("复制", "Copy").to_owned(),
        true,
        false,
        move |cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(copy_snippet.clone()));
            copy_snippet_ws.update(cx, |workspace, cx| {
                workspace.push_log(
                    "已复制 OpenCode 配置".to_owned(),
                    "Copied the OpenCode configuration".to_owned(),
                );
                cx.notify();
            });
        },
    );

    // --- 可选目录限制 ---------------------------------------------------------
    let allow_dirs = settings.allow_dirs.clone();
    let add_dir_ws = workspace.clone();
    let add_dir_button = mcp_button(
        "mcp-add-dir",
        t("限制到目录…", "Restrict to folder…").to_owned(),
        true,
        false,
        move |cx| {
            let dialog = cx
                .background_executor()
                .spawn(async move { rfd::FileDialog::new().pick_folder() });
            let workspace = add_dir_ws.clone();
            cx.spawn(async move |cx| {
                let Some(dir) = dialog.await else {
                    return;
                };
                cx.update(|cx| {
                    workspace.update(cx, |workspace, cx| {
                        workspace.mcp_add_allowed_dir(dir, cx);
                    });
                });
            })
            .detach();
        },
    );
    let clear_dir_ws = workspace.clone();
    let clear_dirs_button = mcp_button(
        "mcp-clear-dirs",
        t("取消目录限制", "Remove directory restriction").to_owned(),
        !allow_dirs.is_empty(),
        false,
        move |cx| {
            clear_dir_ws.update(cx, |workspace, cx| {
                workspace.mcp_clear_allowed_dirs(cx);
            });
        },
    );
    let allow_dirs_note = if allow_dirs.is_empty() {
        t(
            "默认不限制可访问目录（open_program / save_project 可访问进程有权限的任意路径）。",
            "Unrestricted by default: open_program and save_project can use any path the process can access.",
        )
        .to_owned()
    } else {
        format!(
            "{} {}",
            t(
                "仅允许访问用户项目目录及：",
                "Restricted to the per-user projects folder and:"
            ),
            allow_dirs.join(" ; ")
        )
    };

    let save_ws = workspace.clone();
    let save_text = snippet.clone();
    let save_button = mcp_button(
        "mcp-save-config",
        t("保存…", "Save…").to_owned(),
        true,
        false,
        move |cx| {
            // The native dialog blocks its thread, so it runs off the UI thread like the
            // shell's open/import pickers.
            let dialog = cx.background_executor().spawn(async move {
                rfd::FileDialog::new()
                    .set_file_name("opencode.json")
                    .add_filter("JSON", &["json"])
                    .save_file()
            });
            let workspace = save_ws.clone();
            let text = save_text.clone();
            cx.spawn(async move |cx| {
                let Some(path) = dialog.await else {
                    return;
                };
                let result = std::fs::write(&path, text);
                cx.update(|cx| {
                    workspace.update(cx, |workspace, cx| {
                        match result {
                            Ok(()) => workspace.push_log(
                                format!("已保存：{}", path.display()),
                                format!("Saved: {}", path.display()),
                            ),
                            Err(error) => workspace.push_log(
                                format!("保存失败：{error}"),
                                format!("Save failed: {error}"),
                            ),
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        },
    );
    let copy_command = command.clone();
    let copy_command_ws = workspace.clone();
    let copy_command_button = mcp_button(
        "mcp-copy-command",
        t("复制命令", "Copy command").to_owned(),
        true,
        false,
        move |cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(copy_command.clone()));
            copy_command_ws.update(cx, |workspace, cx| {
                workspace.push_log(
                    "已复制 opencode mcp add 命令".to_owned(),
                    "Copied the opencode mcp add command".to_owned(),
                );
                cx.notify();
            });
        },
    );
    let endpoint_line = match settings.transport {
        Transport::Http => format!(
            "{} {}",
            t("把 JSON-RPC 发送到", "POST JSON-RPC to"),
            settings.endpoint()
        ),
        Transport::Stdio => format!(
            "{} {}",
            t("客户端运行", "The client runs"),
            settings.stdio_invocation(&crate::mcp::cli_path())
        ),
    };

    // --- 工具 ---------------------------------------------------------------
    let tools = recraft_mcp::catalog_localized(write_on, lang == crate::i18n::Lang::Zh);
    // A short description wraps to two or three lines, so plain rows run together; IDA's
    // lists separate them with an alternating row band. The card's border and the stripe
    // together make each tool a visible block without adding another scrollbar.
    let palette = crate::theme::palette();
    let mut tool_rows = div()
        .w_full()
        .flex()
        .flex_col()
        .rounded_sm()
        .border_1()
        .border_color(rgb(palette.border))
        .overflow_hidden()
        .bg(rgb(palette.surface_2));
    for (index, (name, description)) in tools.iter().enumerate() {
        tool_rows = tool_rows.child(
            div()
                .id(("mcp-tool", index))
                .test_support()
                .w_full()
                .flex()
                .gap_3()
                .px_2()
                .py_1()
                .bg(rgb(mcp_tool_row_background(palette, index)))
                // A hairline keeps the boundary visible even when the two row bands are
                // close in luminance.
                .when(index + 1 < tools.len(), |this| {
                    this.border_b_1().border_color(rgb(palette.border))
                })
                .child(
                    div()
                        .w(px(136.0))
                        .flex_shrink_0()
                        .font_family("Consolas")
                        .text_color(rgb(crate::theme::listing().name))
                        .child(name.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(rgb(crate::theme::muted()))
                        .child(description.clone()),
                ),
        );
    }
    let tool_count = format!(
        "{} {}",
        tools.len(),
        t(
            "个工具。每个工具都可以用 instance 参数选择已打开的项目。",
            "tools. Every tool accepts an instance argument to pick an open project."
        )
    );

    let body = div()
        .id("mcp-scroll")
        .w_full()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .text_size(px(11.5))
        .text_color(rgb(crate::theme::text()))
        .child(
            div()
                .id("mcp-protocol")
                .cursor_pointer()
                .text_color(rgb(crate::theme::accent()))
                .child(t(
                    "模型上下文协议（modelcontextprotocol.io）",
                    "Model Context Protocol (modelcontextprotocol.io)",
                ))
                .on_click(|_e, _w, cx: &mut gpui_kit::App| {
                    cx.open_url("https://modelcontextprotocol.io");
                }),
        )
        .child(hint(t(
            "整个安装只配置一次。它不绑定任何项目或程序：客户端请求时，服务器会打开任意程序。",
            "One setup for the whole installation. It is not tied to a project or a program: the server opens any program when a client asks for it.",
        )
        .to_owned()))
        .child(hint(t(
            "配置按用户保存一次，并且从不包含程序路径。",
            "The configuration is stored once per user and never contains a program path.",
        )
        .to_owned()))
        .child(mcp_section(t("服务器", "Server").to_owned()))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(start_stop)
                .child(div().text_color(rgb(crate::theme::muted())).child(status)),
        )
        .when(status_note.is_some(), |this| {
            this.child(hint(status_note.clone().unwrap_or_default()))
        })
        .child(port_row)
        .child(hint(t(
            "勾选时固定使用标准端口并禁用输入框；取消勾选即可自行输入（0 等同于空着不填）。",
            "On pins the standard port and disables the field; off lets the port be typed (0 is the same as an empty field).",
        )
        .to_owned()))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .w(px(52.0))
                        .text_color(rgb(crate::theme::muted()))
                        .child(t("令牌", "Token")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family("Consolas")
                        .text_size(px(10.5))
                        .child(token_value),
                ),
        )
        .child(
            div()
                .flex()
                .gap_2()
                .child(copy_token_button)
                .child(new_token_button),
        )
        .child(hint(t(
            "HTTP 客户端用 Authorization: Bearer … 携带此令牌。",
            "HTTP clients send this token as Authorization: Bearer …",
        )
        .to_owned()))
        .child(read_only_toggle)
        .child(hint(t(
            "默认关闭，服务器可写。勾选后只注册读工具、服务器为只读，写工具调用会被拒绝；下次启动生效。写操作走与本窗口相同的命令总线，可以撤销。",
            "Off by default, so the server can write. Check to serve read tools only: write tool calls are rejected. Takes effect on the next start. Writes go through the same command bus as this window and can be undone.",
        )
        .to_owned()))
        .child(div().flex().gap_2().child(add_dir_button).child(clear_dirs_button))
        .child(hint(allow_dirs_note))
        .child(hint(t(
            "目录限制改动下次启动生效；导入的程序大小上限为 1 GiB。",
            "Directory restriction changes take effect on the next start; imported programs are capped at 1 GiB.",
        )
        .to_owned()))
        .when(running, |this| {
            this.child(hint(format!(
                "{} {}",
                t("正在监听", "Listening on"),
                state.endpoint
            )))
        })
        .child(mcp_section(t("OpenCode 配置", "OpenCode configuration").to_owned()))
        .child(hint(t(
            "把下面的内容放进项目的 opencode.json，或全局的 ~/.config/opencode/opencode.json。OpenCode V2 从 mcp.servers 下读取服务器。",
            "Paste this into a project's opencode.json, or the global ~/.config/opencode/opencode.json. OpenCode V2 reads servers under mcp.servers.",
        )
        .to_owned()))
        .child(hint(t(
            "OpenCode 会在文件变化时重新加载，不需要重启。",
            "OpenCode reloads the file when it changes; no restart is needed.",
        )
        .to_owned()))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_3()
                .child(http_radio)
                .child(stdio_radio),
        )
        .child(mcp_code_block(snippet))
        .child(
            div()
                .flex()
                .gap_2()
                .child(copy_snippet_button)
                .child(save_button),
        )
        .child(hint(t(
            "也可以让 OpenCode 自己写入这一项：",
            "Or let OpenCode write the entry:",
        )
        .to_owned()))
        .child(mcp_code_block(command))
        .child(div().flex().gap_2().child(copy_command_button))
        .child(hint(endpoint_line))
        .child(hint(t(
            "任何 MCP 客户端都可以读取函数、反汇编、伪代码、字符串、交叉引用和字节。服务器默认可写（可勾选只读模式），从不运行被分析的程序。",
            "Any MCP client can read functions, disassembly, pseudo-code, strings, cross references and bytes. The server allows writes by default (check Read-only to disable them) and never runs the program.",
        )
        .to_owned()))
        .child(mcp_section(t("工具", "Tools").to_owned()))
        .child(tool_rows)
        .child(hint(tool_count))
        // The component library's scroll area: it owns the wheel handling and the
        // overlay scrollbar (a bare `overflow_y_scroll` div has neither).
        .overflow_y_scrollbar();
    div()
        .size_full()
        .min_w_0()
        .min_h_0()
        .child(body)
        .into_any_element()
}

/// Background of one MCP tool row. The odd-row stripe uses its own palette token:
/// reusing `surface_1` made it identical to the MCP window background, so at the list
/// edges the alternating rows could not be told apart from the panel behind them.
fn mcp_tool_row_background(palette: crate::theme::Palette, index: usize) -> u32 {
    if index.is_multiple_of(2) {
        palette.surface_2
    } else {
        palette.row_alt
    }
}

/// Colours for one AI sidebar message: a role label and the message body. The
/// chat used to paint both with hard-coded dark-theme greys, cyan and red
/// (the assistant's answer was #d4d4d4), which nearly vanished on the default
/// light theme. Both now come from the active palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AiMessageColors {
    label: u32,
    text: u32,
}

fn ai_message_colors(
    role: crate::workspace::AiRole,
    palette: crate::theme::Palette,
) -> AiMessageColors {
    use crate::workspace::AiRole;
    match role {
        AiRole::User => AiMessageColors {
            label: palette.accent,
            text: palette.text,
        },
        AiRole::Assistant => AiMessageColors {
            label: palette.text,
            text: palette.text,
        },
        AiRole::Tool => AiMessageColors {
            label: palette.muted,
            text: palette.muted,
        },
        AiRole::Thinking => AiMessageColors {
            label: palette.muted,
            text: palette.muted,
        },
        AiRole::System => AiMessageColors {
            label: palette.danger,
            text: palette.danger,
        },
    }
}

/// One-click whole-answer copy, styled after DSH's message actions: a quiet
/// icon-only button under the answer, a hover wash, and a one-second check mark
/// with a "copied" tooltip. Partial selections still use the Markdown view's
/// native text selection + Ctrl+C; this copies the complete original answer
/// verbatim (including Markdown markers) so formatting can be pasted elsewhere.
fn ai_copy_answer_button(
    index: usize,
    text: String,
    copied: bool,
    hover_reveal: Option<gpui_kit::SharedString>,
    view: Entity<PaneView>,
    lang: crate::i18n::Lang,
    palette: crate::theme::Palette,
) -> AnyElement {
    let tooltip_label = crate::i18n::pick(
        lang,
        if copied { "已复制" } else { "复制" },
        if copied { "Copied" } else { "Copy" },
    )
    .to_owned();
    let accessible = crate::i18n::pick(
        lang,
        if copied {
            "已复制 AI 回答"
        } else {
            "复制 AI 回答"
        },
        if copied {
            "Copied AI answer"
        } else {
            "Copy AI answer"
        },
    );
    let mut button = div()
        .id(("ai-copy", index))
        .test_support()
        .role(gpui_kit::Role::Button)
        .aria_label(accessible)
        .size(px(24.0))
        .flex_none()
        .ml(px(-5.0))
        .mt(px(2.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded_sm()
        .text_color(rgb(palette.muted))
        .cursor_pointer()
        .hover(move |style| {
            style
                .bg(rgb(palette.surface_2))
                .text_color(rgb(palette.text))
        })
        .tooltip(move |window, cx| Tooltip::new(tooltip_label.clone()).build(window, cx))
        .child(
            Icon::new(if copied {
                IconName::Check
            } else {
                IconName::Copy
            })
            .size(px(14.0)),
        )
        .on_click(move |_event, _window, cx: &mut gpui_kit::App| {
            view.update(cx, |pane, cx| {
                pane.copy_ai_answer(index, text.clone(), cx);
            });
        });
    if let Some(group) = hover_reveal {
        // DSH keeps the latest answer's actions visible and reveals older
        // answers' actions on hover; opacity keeps the layout stable.
        button = button
            .opacity(0.0)
            .group_hover(group, |style| style.opacity(1.0));
    }
    button.into_any_element()
}

/// Font size of the AI prompt text, matching the pane's body text.
const AI_INPUT_FONT_SIZE: f32 = 11.5;
/// Height of one painted prompt row.
const AI_INPUT_LINE_H: f32 = 16.0;
/// The prompt box grows with its rows up to this many, then scrolls under a
/// fixed viewport with the caret's row kept visible.
const AI_INPUT_MAX_ROWS: usize = 6;
/// Soft-wrap width used for the first frame, before the text column has been
/// measured during prepaint.
const AI_INPUT_FALLBACK_WRAP_WIDTH: f32 = 280.0;

/// Notice shown at the top of the AI sidebar while no project is open. The
/// assistant can only read an analysed binary, so instead of letting an ask go
/// nowhere it points at the two ways to open one.
fn ai_open_project_prompt(lang: crate::i18n::Lang, workspace: Entity<Workspace>) -> AnyElement {
    let title = crate::i18n::pick(
        lang,
        "请先打开一个文件或项目",
        "Open a file or project first",
    );
    let hint = crate::i18n::pick(
        lang,
        "AI 助手需要分析已打开的二进制，打开后就可以在这里提问。",
        "The AI assistant analyses an opened binary. Open one to ask questions here.",
    );
    let request = {
        let workspace = workspace.clone();
        move |wanted: crate::workspace::WelcomeRequest| {
            let workspace = workspace.clone();
            move |_event: &gpui_kit::ClickEvent,
                  _window: &mut gpui_kit::Window,
                  cx: &mut gpui_kit::App| {
                workspace.update(cx, |workspace, cx| {
                    workspace.pending_request = Some(wanted.clone());
                    cx.notify();
                });
            }
        }
    };
    div()
        .id("ai-needs-project")
        .test_support()
        .aria_label(title)
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded_md()
        .bg(rgb(crate::theme::surface_2()))
        .border_1()
        .border_color(rgb(crate::theme::border()))
        .child(
            div()
                .text_size(px(12.5))
                .text_color(rgb(crate::theme::text()))
                .child(title),
        )
        .child(
            div()
                .text_size(px(11.0))
                .text_color(rgb(crate::theme::muted()))
                .child(hint),
        )
        .child(
            div()
                .flex()
                .gap_2()
                .child(
                    div()
                        .id("ai-open-file")
                        .test_support()
                        .px_3()
                        .py_1()
                        .rounded_sm()
                        .bg(rgb(crate::theme::accent()))
                        .text_color(rgb(crate::theme::surface_0()))
                        .text_size(px(11.5))
                        .cursor_pointer()
                        .child(crate::i18n::pick(lang, "打开文件…", "Open file…"))
                        .on_click(request(crate::workspace::WelcomeRequest::ImportFile)),
                )
                .child(
                    div()
                        .id("ai-open-project")
                        .test_support()
                        .px_3()
                        .py_1()
                        .rounded_sm()
                        .border_1()
                        .border_color(rgb(crate::theme::border()))
                        .text_color(rgb(crate::theme::text()))
                        .text_size(px(11.5))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgb(crate::theme::surface_1())))
                        .child(crate::i18n::pick(lang, "打开项目…", "Open project…"))
                        .on_click(request(crate::workspace::WelcomeRequest::OpenProject)),
                ),
        )
        .into_any_element()
}

/// Notice shown at the top of the AI sidebar while no provider is configured.
/// Asking would only reach the placeholder provider and fail, so the notice opens the
/// settings window instead and the prompt keeps the draft until a provider is enabled.
fn ai_open_settings_prompt(lang: crate::i18n::Lang, workspace: Entity<Workspace>) -> AnyElement {
    let title = crate::i18n::pick(
        lang,
        "尚未配置 AI 助手",
        "AI assistant is not configured yet",
    );
    let hint = crate::i18n::pick(
        lang,
        "先在 AI 设置里选择模型服务并填写 API 密钥（DeepSeek、OpenCode Go 或自定义 OpenAI 兼容端点）。",
        "First choose a model provider and enter an API key in AI settings (DeepSeek, OpenCode Go or a custom OpenAI-compatible endpoint).",
    );
    div()
        .id("ai-needs-config")
        .test_support()
        .aria_label(title)
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded_md()
        .bg(rgb(crate::theme::surface_2()))
        .border_1()
        .border_color(rgb(crate::theme::border()))
        .child(
            div()
                .text_size(px(12.5))
                .text_color(rgb(crate::theme::text()))
                .child(title),
        )
        .child(
            div()
                .text_size(px(11.0))
                .text_color(rgb(crate::theme::muted()))
                .child(hint),
        )
        .child(
            // A flex row keeps the button at its label's width instead of stretching
            // it across the whole card.
            div().flex().child(
                div()
                    .id("ai-open-settings")
                    .test_support()
                    .px_3()
                    .py_1()
                    .rounded_sm()
                    .bg(rgb(crate::theme::accent()))
                    .text_color(rgb(crate::theme::surface_0()))
                    .text_size(px(11.5))
                    .cursor_pointer()
                    .child(crate::i18n::pick(
                        lang,
                        "打开 AI 设置…",
                        "Open AI settings…",
                    ))
                    .on_click(move |_e, _w, cx: &mut gpui_kit::App| {
                        workspace.update(cx, |workspace, cx| {
                            workspace.request_ai_window = true;
                            cx.notify();
                        });
                    }),
            ),
        )
        .into_any_element()
}

/// The AI sidebar: message list, input bar, status line.
#[allow(clippy::too_many_arguments)]
fn ai_pane(
    state: &crate::workspace::AiState,
    copy_feedback: &AiCopyFeedback,
    input: &TextInput,
    lang: crate::i18n::Lang,
    has_project: bool,
    workspace: Entity<Workspace>,
    view: Entity<PaneView>,
    caret_blink_visible: bool,
    window: &mut Window,
    wrap_width: f32,
    input_scroll: &gpui_kit::ScrollHandle,
    shortcuts: &crate::shortcuts::SharedShortcuts,
) -> AnyElement {
    use crate::workspace::AiRole;
    let chat_scroll = &state.chat_scroll;
    let analyze = workspace.clone();
    let fresh = workspace.clone();
    let attach = workspace.clone();
    let open_settings = workspace.clone();
    let toggle_thinking = workspace.clone();
    let attach_on = state.attach_selection;
    let thinking_on = state.thinking;
    let send_key =
        crate::shortcuts::read(shortcuts).binding_label(crate::shortcuts::ShortcutAction::AiSend);
    let toolbar = div()
        .flex()
        .items_center()
        .gap_2()
        .text_size(px(11.0))
        .child(
            div()
                .id("ai-analyze")
                .test_support()
                .px_2()
                .h(px(20.0))
                .flex()
                .items_center()
                .rounded_sm()
                .bg(rgb(crate::theme::surface_2()))
                .cursor_pointer()
                .child(crate::i18n::pick(lang, "分析", "Analyze"))
                .on_click(move |_e, _w, cx: &mut gpui_kit::App| {
                    analyze.update(cx, |workspace, cx| workspace.ai_analyze(cx));
                }),
        )
        .child(
            div()
                .id("ai-new-chat")
                .test_support()
                .px_2()
                .h(px(20.0))
                .flex()
                .items_center()
                .rounded_sm()
                .bg(rgb(crate::theme::surface_2()))
                .cursor_pointer()
                .child(crate::i18n::pick(lang, "新对话", "New chat"))
                .on_click(move |_e, _w, cx: &mut gpui_kit::App| {
                    fresh.update(cx, |workspace, cx| workspace.ai_new_chat(cx));
                }),
        )
        .child(
            div()
                .id("ai-attach")
                .test_support()
                .px_1()
                .cursor_pointer()
                .text_color(rgb(crate::theme::muted()))
                .child(if attach_on {
                    crate::i18n::pick(lang, "☑ 附带选中内容", "☑ attach selection")
                } else {
                    crate::i18n::pick(lang, "☐ 附带选中内容", "☐ attach selection")
                })
                .on_click(move |_e, _w, cx: &mut gpui_kit::App| {
                    attach.update(cx, |workspace, cx| {
                        workspace.ai.attach_selection = !workspace.ai.attach_selection;
                        cx.notify();
                    });
                }),
        )
        .child(
            div()
                .id("ai-thinking-toggle")
                .test_support()
                .px_1()
                .cursor_pointer()
                .text_color(rgb(crate::theme::muted()))
                .child(if thinking_on {
                    crate::i18n::pick(lang, "☑ 思考模式", "☑ thinking")
                } else {
                    crate::i18n::pick(lang, "☐ 思考模式", "☐ thinking")
                })
                .on_click(move |_e, _w, cx: &mut gpui_kit::App| {
                    toggle_thinking.update(cx, |workspace, cx| {
                        workspace.ai.thinking = !workspace.ai.thinking;
                        cx.notify();
                    });
                }),
        )
        .child(div().flex_1())
        .child(
            div()
                .id("ai-settings-open")
                .test_support()
                .px_2()
                .h(px(20.0))
                .flex()
                .items_center()
                .rounded_sm()
                .bg(rgb(crate::theme::surface_2()))
                .cursor_pointer()
                .child(crate::i18n::pick(lang, "设置", "Settings"))
                .on_click(move |_e, _w, cx: &mut gpui_kit::App| {
                    open_settings.update(cx, |workspace, cx| {
                        workspace.request_ai_window = true;
                        cx.notify();
                    });
                }),
        );
    // Keep the newest message in view while the transcript is pinned to the bottom.
    // Once the user wheels up to read history, the pin is released so arriving
    // tokens do not pull the view away from what they are reading.
    if chat_scroll.offset().y + chat_scroll.max_offset().y <= px(1.0) {
        chat_scroll.scroll_to_bottom();
    }
    let mut list = div()
        .id("ai-messages")
        .test_support()
        .size_full()
        .overflow_y_scroll()
        .track_scroll(chat_scroll)
        .flex()
        .flex_col()
        .gap_1();
    if state.messages.is_empty() && has_project && state.configured {
        list = list.child(
            div()
                .text_size(px(11.5))
                .text_color(rgb(crate::theme::muted()))
                .child(crate::i18n::pick(
                    lang,
                    "问这个二进制里的问题，例如「这个函数在做什么」。",
                    "Ask about this binary, e.g. \"what does this function do?\"",
                )),
        );
    }
    let palette = crate::theme::palette();
    for (index, message) in state.messages.iter().enumerate() {
        if message.role == AiRole::Thinking {
            let open = message.open;
            let chars = message.text.chars().count();
            let header = format!(
                "{} {} · {} {}",
                if open { "▾" } else { "▸" },
                crate::i18n::pick(lang, "思考过程", "Thinking"),
                chars,
                crate::i18n::pick(lang, "字", "chars"),
            );
            let toggle_ws = workspace.clone();
            let mut block = div().flex().flex_col().flex_shrink_0().gap_1().child(
                div()
                    .id(("ai-thinking-header", index))
                    .test_support()
                    .flex()
                    .items_center()
                    .text_size(px(11.0))
                    .text_color(rgb(crate::theme::muted()))
                    .cursor_pointer()
                    .child(header)
                    .on_click(move |_e, _w, cx: &mut gpui_kit::App| {
                        toggle_ws.update(cx, |workspace, cx| {
                            workspace.ai_toggle_thinking(index, cx);
                        });
                    }),
            );
            if open {
                block = block.child(
                    div()
                        .id(("ai-thinking-body", index))
                        .test_support()
                        .pl(px(12.0))
                        .min_w_0()
                        .text_size(px(10.5))
                        .text_color(rgb(crate::theme::muted()))
                        .child(gpui_kit::base::SelectableText::new(
                            ("ai-thinking-body", index),
                            message.text.clone(),
                        )),
                );
            }
            list = list.child(block);
            continue;
        }
        let label = match message.role {
            AiRole::User => crate::i18n::pick(lang, "你", "You"),
            AiRole::Assistant => "AI",
            AiRole::Tool => crate::i18n::pick(lang, "工具", "Tool"),
            AiRole::System => crate::i18n::pick(lang, "错误", "Error"),
            AiRole::Thinking => unreachable!("thinking blocks are rendered above"),
        };
        let colors = ai_message_colors(message.role, palette);
        let body: AnyElement = if message.role == AiRole::Assistant {
            // Model answers are Markdown. The rich text view parses headings, emphasis,
            // lists, tables, links and fenced code while keeping the text selectable for
            // partial copies; user/tool/system rows stay literal text.
            gpui_kit::component::text::TextView::markdown(
                ("ai-message", index),
                message.text.clone(),
            )
            .selectable(true)
            .selection_format(gpui_kit::component::text::SelectionFormat::Plain)
            .into_any_element()
        } else {
            gpui_kit::base::SelectableText::new(("ai-message", index), message.text.clone())
                .into_any_element()
        };
        let label_column = div()
            .w(px(34.0))
            .flex_none()
            .flex()
            .flex_col()
            .items_start()
            .gap_1()
            .child(div().text_color(rgb(colors.label)).child(label));
        let has_copy = message.role == AiRole::Assistant
            && !message.text.is_empty()
            && !state.message_is_streaming(index);
        let reveal_on_hover = has_copy && index + 1 < state.messages.len();
        let row_group: gpui_kit::SharedString = format!("ai-copy-row-{index}").into();
        let mut content_column = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .items_start()
            .gap_1()
            .text_color(rgb(colors.text))
            .child(
                div()
                    .id(("ai-message-body", index))
                    .test_support()
                    .w_full()
                    .min_w_0()
                    .child(body),
            );
        if has_copy {
            content_column = content_column.child(ai_copy_answer_button(
                index,
                message.text.clone(),
                copy_feedback.is_copied(index, &message.text),
                reveal_on_hover.then(|| row_group.clone()),
                view.clone(),
                lang,
                palette,
            ));
        }
        let mut row = div()
            .id(("ai-message-row", index))
            .test_support()
            .flex()
            .flex_shrink_0()
            .gap_2()
            .text_size(px(11.5));
        if reveal_on_hover {
            row = row.group(row_group);
        }
        list = list.child(row.child(label_column).child(content_column));
    }

    let focus = state.focus.clone();
    let ime_focus = state.focus.clone();
    let status_ws = workspace.clone();
    let busy = state.busy;
    // Only the focused, idle prompt in an active window paints a caret, and only
    // during the visible half of its blink cycle.
    let caret_visible =
        caret_blink_visible && !busy && window.is_window_active() && state.focus.is_focused(window);
    // Painted rows are logical lines soft-wrapped at the column width that was
    // measured during the last prepaint. No newline is inserted by wrapping.
    let rows = crate::ai_settings::prompt_rows(input, wrap_width, AI_INPUT_FONT_SIZE, window);
    // The layout used to translate clicks. While an IME preview is shown a click
    // drops that preview, so translate against the committed text's rows instead.
    let hit_layout = if input.marked().is_some_and(|marked| !marked.is_empty()) {
        let mut plain = input.clone();
        plain.unmark();
        let plain_rows =
            crate::ai_settings::prompt_rows(&plain, wrap_width, AI_INPUT_FONT_SIZE, window);
        crate::ai_settings::prompt_hit_layout(&plain_rows, plain.text())
    } else {
        crate::ai_settings::prompt_hit_layout(&rows, input.text())
    };
    let hit_layout = Rc::new(hit_layout);
    let total_rows = rows.len().max(1);
    let visible_rows = total_rows.min(AI_INPUT_MAX_ROWS);
    let viewport_h = px(visible_rows as f32 * AI_INPUT_LINE_H);
    // Once the text fits again (sent, cleared) the viewport starts at the top.
    if total_rows <= AI_INPUT_MAX_ROWS && input_scroll.offset().y.as_f32() != 0.0 {
        input_scroll.set_offset(gpui_kit::point(px(0.0), px(0.0)));
    }
    let rows: Vec<Vec<_>> = rows
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|mut piece| {
                    // The busy state hides the caret just as the old painted "|" did.
                    piece.caret = piece.caret && caret_visible;
                    piece
                })
                .collect()
        })
        .collect();
    let text_origin: Rc<Cell<Option<(Pixels, Pixels)>>> = Rc::new(Cell::new(None));
    let sink = text_origin.clone();
    let down_origin = text_origin.clone();
    let drag_origin = text_origin;
    let down_layout = hit_layout.clone();
    let drag_layout = hit_layout;
    let down_view = view.clone();
    let drag_view = view.clone();
    let up_view = view.clone();
    let key_view = view.clone();
    let overlay_view = view.clone();
    let outer_view = view.clone();
    let measure_view = view;
    let down_focus = focus.clone();
    let outer_focus = focus.clone();
    let line_h = px(AI_INPUT_LINE_H).as_f32().max(1.0);
    let text_rows = div()
        .id("ai-input-text")
        .test_support()
        .relative()
        .flex()
        .flex_col()
        .on_prepaint(move |bounds, _, _| {
            sink.set(Some((bounds.origin.x, bounds.origin.y)));
        })
        .children(rows.into_iter().map(|row| {
            div()
                .h(px(AI_INPUT_LINE_H))
                .flex()
                .items_center()
                .whitespace_nowrap()
                .children(row.iter().map(crate::ai_settings::piece_span))
        }));
    let input_view = div()
        .id("ai-input-viewport")
        .test_support()
        .relative()
        .flex_1()
        .min_w_0()
        .h(viewport_h)
        .on_prepaint(move |bounds, _, cx| {
            // The dock, not the window, decides how wide the prompt column is.
            // Read the resolved width back so the next frame wraps at the same
            // place the glyphs are painted.
            let width = bounds.size.width.as_f32();
            measure_view.update(cx, |pane, cx| {
                if (pane.ai_wrap_width - width).abs() > 0.5 {
                    pane.ai_wrap_width = width;
                    cx.notify();
                }
            });
        })
        .on_mouse_down(gpui_kit::MouseButton::Left, move |event, window, cx| {
            window.focus(&down_focus, cx);
            let (left, top) = down_origin
                .get()
                .unwrap_or((event.position.x, event.position.y));
            let x = (event.position.x - left).as_f32();
            let y = (event.position.y - top).as_f32().max(0.0);
            let row = (y / line_h).floor() as usize;
            let index = crate::ai_settings::prompt_hit_index(
                &down_layout,
                row,
                x,
                AI_INPUT_FONT_SIZE,
                window,
            );
            let shift = event.modifiers.shift;
            let click_count = event.click_count;
            down_view.update(cx, |pane, cx| {
                pane.ai_pointer_down(index, shift, click_count, window, cx);
            });
            cx.stop_propagation();
        })
        .on_mouse_move(move |event, window, cx| {
            if event.pressed_button != Some(MouseButton::Left) {
                return;
            }
            let (left, top) = drag_origin
                .get()
                .unwrap_or((event.position.x, event.position.y));
            let x = (event.position.x - left).as_f32();
            let y = (event.position.y - top).as_f32().max(0.0);
            let row = (y / line_h).floor() as usize;
            let index = crate::ai_settings::prompt_hit_index(
                &drag_layout,
                row,
                x,
                AI_INPUT_FONT_SIZE,
                window,
            );
            drag_view.update(cx, |pane, cx| pane.ai_pointer_move(index, cx));
        })
        .on_mouse_up(MouseButton::Left, move |_event, _window, cx| {
            up_view.update(cx, |pane, cx| pane.ai_pointer_up(cx));
        })
        .child(
            div()
                .id("ai-input-scroll")
                .size_full()
                .flex()
                .flex_col()
                .items_start()
                .overflow_y_scroll()
                .track_scroll(input_scroll)
                .child(text_rows),
        )
        // Overlay scrollbar follows the same handle that reveals the caret row.
        .child(gpui_kit::base::Scrollbar::vertical(input_scroll).viewport_from_layout())
        .child(crate::ime::input_overlay(vec![ime_focus], overlay_view));
    div()
        .size_full()
        .min_w_0()
        .overflow_hidden()
        .flex()
        .flex_col()
        .gap_2()
        .p_2()
        .text_size(px(11.5))
        .child(
            div()
                .id("ai-status")
                .test_support()
                .cursor_pointer()
                .hover(|style| style.bg(rgb(crate::theme::surface_2())))
                .text_color(rgb(crate::theme::muted()))
                .child(state.status.text(lang))
                .on_click(move |_e, _w, cx: &mut gpui_kit::App| {
                    status_ws.update(cx, |workspace, cx| {
                        workspace.request_ai_window = true;
                        cx.notify();
                    });
                }),
        )
        .child(toolbar)
        .children((!has_project).then(|| ai_open_project_prompt(lang, workspace.clone())))
        .children(
            (has_project && !state.configured)
                .then(|| ai_open_settings_prompt(lang, workspace.clone())),
        )
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .child(list)
                // The component library's overlay scrollbar follows our handle, so a
                // wheel scroll, thumb drag and programmatic pin share one position.
                .child(gpui_kit::base::Scrollbar::vertical(chat_scroll).viewport_from_layout()),
        )
        .child(
            div()
                .id("ai-input")
                .test_support()
                .track_focus(&focus)
                .w_full()
                .min_w_0()
                .px_2()
                .py_1()
                .flex()
                .flex_col()
                .items_start()
                .gap_1()
                .bg(rgb(crate::theme::surface_1()))
                .border_1()
                .border_color(rgb(crate::theme::border_strong()))
                .rounded_sm()
                .font_family("Consolas")
                .text_size(px(AI_INPUT_FONT_SIZE))
                .text_color(rgb(crate::theme::text()))
                .cursor_text()
                .on_mouse_down(gpui_kit::MouseButton::Left, move |_e, window, cx| {
                    window.focus(&outer_focus, cx);
                    outer_view.update(cx, |pane, cx| pane.wake_ai_caret(window, cx));
                })
                .on_key_down(
                    move |event: &gpui_kit::KeyDownEvent, window, cx: &mut gpui_kit::App| {
                        let handled =
                            key_view.update(cx, |pane, cx| pane.ai_key_down(event, window, cx));
                        if handled {
                            cx.stop_propagation();
                        }
                    },
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_start()
                        .gap_2()
                        .child(
                            div()
                                .text_color(rgb(crate::theme::muted()))
                                .h(px(AI_INPUT_LINE_H))
                                .flex()
                                .items_center()
                                .child(">"),
                        )
                        .child(input_view),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .justify_end()
                        .text_size(px(10.5))
                        .text_color(rgb(crate::theme::muted()))
                        .child(if busy {
                            crate::i18n::pick_owned(
                                lang,
                                "运行中…".to_owned(),
                                "Running…".to_owned(),
                            )
                        } else {
                            crate::i18n::pick_owned(
                                lang,
                                format!("{send_key} 发送 · Shift+Enter 换行 · Esc 清空"),
                                format!("{send_key} sends · Shift+Enter newline · Esc clears"),
                            )
                        }),
                ),
        )
        .into_any_element()
}

/// Read the shared language cell (0 = zh, 1 = en).
fn lang_of(cell: &std::sync::Arc<std::sync::atomic::AtomicU8>) -> crate::i18n::Lang {
    crate::i18n::Lang::from_u8(cell.load(std::sync::atomic::Ordering::Relaxed))
}

/// The struct-creation form (name, size, then fields one at a time).
fn struct_form(
    draft: &crate::workspace::StructDraft,
    focus: gpui_kit::FocusHandle,
    lang: crate::i18n::Lang,
    workspace: Entity<Workspace>,
    marked: Option<&str>,
    view: Entity<PaneView>,
) -> AnyElement {
    let slots = [
        (crate::i18n::pick(lang, "名字", "Name"), draft.name.clone()),
        (crate::i18n::pick(lang, "大小", "Size"), draft.size.clone()),
        (
            crate::i18n::pick(lang, "偏移", "Offset"),
            draft.field_offset.clone(),
        ),
        (
            crate::i18n::pick(lang, "类型", "Kind"),
            draft.field_kind.clone(),
        ),
        (
            crate::i18n::pick(lang, "字段名", "Field name"),
            draft.field_name.clone(),
        ),
    ];
    let keys = workspace.clone();
    let mut body = div()
        .size_full()
        .min_w_0()
        .p_2()
        .flex()
        .flex_col()
        .gap_1()
        .text_size(px(11.5))
        .bg(rgb(crate::theme::surface_1()))
        .track_focus(&focus)
        .on_mouse_down(gpui_kit::MouseButton::Left, {
            let focus = focus.clone();
            move |_event, window, cx| window.focus(&focus, cx)
        })
        .on_key_down(
            move |event: &gpui_kit::KeyDownEvent, _window, cx: &mut gpui_kit::App| match event
                .keystroke
                .key
                .as_str()
            {
                "escape" => {
                    keys.update(cx, |workspace, cx| {
                        workspace.struct_draft = None;
                        cx.notify();
                    });
                }
                "enter" => {
                    keys.update(cx, |workspace, cx| workspace.save_struct_form(cx));
                }
                "tab" => {
                    keys.update(cx, |workspace, cx| {
                        if let Some(draft) = workspace.struct_draft.as_mut() {
                            draft.focus = (draft.focus + 1) % 5;
                        }
                        cx.notify();
                    });
                }
                "backspace" => {
                    keys.update(cx, |workspace, cx| {
                        if let Some(draft) = workspace.struct_draft.as_mut() {
                            crate::workspace::edit_struct_field(draft, None, true);
                        }
                        cx.notify();
                    });
                }
                // Printable text arrives through the IME/input handler.
                _ => {}
            },
        )
        .child(
            div()
                .text_color(rgb(crate::theme::muted()))
                .child(crate::i18n::pick(
                    lang,
                    "新建结构体（Enter 保存 · Esc 取消 · Tab 切换）",
                    "New struct (Enter saves · Esc cancels · Tab moves)",
                )),
        );
    for (index, (label, value)) in slots.iter().enumerate() {
        let active = index == draft.focus;
        let value = if active {
            format!("{value}{}", marked.unwrap_or(""))
        } else {
            value.clone()
        };
        body = body.child(
            div()
                .id(("struct-field", index))
                .test_support()
                .h(px(22.0))
                .px_2()
                .flex()
                .items_center()
                .gap_2()
                .bg(rgb(if active {
                    crate::theme::surface_2()
                } else {
                    crate::theme::surface_1()
                }))
                .text_color(rgb(if active {
                    crate::theme::accent()
                } else {
                    crate::theme::text()
                }))
                .child(div().w(px(56.0)).child(*label))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_nowrap()
                        .when(active, |cell| {
                            cell.relative()
                                .child(crate::ime::input_overlay(vec![focus.clone()], view.clone()))
                        })
                        .child(value),
                ),
        );
    }
    for field in &draft.fields {
        body = body.child(
            div()
                .px_2()
                .text_color(rgb(crate::theme::muted()))
                .child(format!(
                    "+0x{:X} {} {}",
                    field.offset, field.kind, field.name
                )),
        );
    }
    let add = workspace.clone();
    let save = workspace.clone();
    body.child(
        div()
            .flex()
            .gap_2()
            .child(
                div()
                    .id("struct-add-field")
                    .test_support()
                    .px_2()
                    .h(px(24.0))
                    .flex()
                    .items_center()
                    .rounded_sm()
                    .bg(rgb(crate::theme::surface_2()))
                    .cursor_pointer()
                    .child(crate::i18n::pick(lang, "添加字段", "Add field"))
                    .on_click(move |_e, _w, cx: &mut gpui_kit::App| {
                        add.update(cx, |workspace, cx| {
                            if let Some(draft) = workspace.struct_draft.as_mut()
                                && let Err(error) = draft.push_field(lang)
                            {
                                workspace.push_log(
                                    format!("字段未添加：{error}"),
                                    format!("Field not added: {error}"),
                                );
                            }
                            cx.notify();
                        });
                    }),
            )
            .child(
                div()
                    .id("struct-save")
                    .test_support()
                    .px_3()
                    .h(px(24.0))
                    .flex()
                    .items_center()
                    .rounded_sm()
                    .bg(rgb(crate::theme::accent()))
                    .text_color(rgb(crate::theme::surface_1()))
                    .cursor_pointer()
                    .child(crate::i18n::pick(lang, "保存", "Save"))
                    .on_click(move |_e, _w, cx: &mut gpui_kit::App| {
                        save.update(cx, |workspace, cx| workspace.save_struct_form(cx));
                    }),
            ),
    )
    .into_any_element()
}

/// Row count shown in a list's filter bar: filtered rows out of the loaded total.
pub(crate) fn show_count(lang: crate::i18n::Lang, shown: usize, total: usize) -> String {
    if shown == total {
        crate::i18n::pick_owned(lang, format!("共 {total} 条"), format!("{total} rows"))
    } else {
        crate::i18n::pick_owned(
            lang,
            format!("{shown} / {total} 条"),
            format!("{shown} / {total} rows"),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;
    use gpui_kit::test::TestQueryExt as _;
    use gpui_kit::test::TestWindowExt;
    use std::sync::atomic::Ordering;

    /// WCAG 2.x relative luminance and contrast ratio for sRGB hex colours.
    fn relative_luminance(color: u32) -> f32 {
        fn channel(value: u32) -> f32 {
            let value = value as f32 / 255.0;
            if value <= 0.03928 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * channel((color >> 16) & 0xff)
            + 0.7152 * channel((color >> 8) & 0xff)
            + 0.0722 * channel(color & 0xff)
    }

    fn contrast_ratio(a: u32, b: u32) -> f32 {
        let (a, b) = (relative_luminance(a), relative_luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[gpui_kit::test]
    fn pane_label_follows_the_language_cell(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        let pane =
            cx.update(|cx| cx.new(|cx| PaneView::new(Pane::Functions, workspace.clone(), cx)));
        assert_eq!(pane.read_with(cx, |view, _| view.panel_name()), "函数");
        workspace.update(cx, |workspace, _| {
            workspace
                .lang_cell
                .store(crate::i18n::Lang::En.code_u8(), Ordering::Relaxed);
        });
        assert_eq!(pane.read_with(cx, |view, _| view.panel_name()), "Functions");
        workspace.update(cx, |workspace, _| {
            workspace
                .lang_cell
                .store(crate::i18n::Lang::Zh.code_u8(), Ordering::Relaxed);
        });
        assert_eq!(pane.read_with(cx, |view, _| view.panel_name()), "函数");
    }

    #[test]
    fn pane_names_are_unique_in_both_languages() {
        use std::collections::HashSet;
        let mut zh = HashSet::new();
        let mut en = HashSet::new();
        let mut keys = HashSet::new();
        for pane in Pane::all().iter().copied().chain([Pane::Ai]) {
            assert!(
                zh.insert(pane.title(crate::i18n::Lang::Zh)),
                "duplicate zh name"
            );
            assert!(
                en.insert(pane.title(crate::i18n::Lang::En)),
                "duplicate en name"
            );
            assert!(keys.insert(pane.key()), "duplicate key");
        }
    }

    /// The reported bug: a control that only ever got a Chinese literal kept showing
    /// Chinese after switching. Every label the panels render must exist in English,
    /// so the English branch must not fall back to a CJK string.
    #[test]
    fn english_labels_contain_no_cjk() {
        fn cjk(text: &str) -> bool {
            text.chars()
                .any(|ch| ('\u{4e00}'..='\u{9fff}').contains(&ch))
        }
        for pane in Pane::all().iter().copied().chain([Pane::Ai]) {
            assert!(!cjk(pane.title(crate::i18n::Lang::En)), "{:?}", pane);
        }
        for entry in crate::disasm::PALETTE.iter() {
            let label = entry.label(crate::i18n::Lang::En);
            let hint = entry.hint(crate::i18n::Lang::En);
            assert!(!cjk(label), "palette label: {label}");
            assert!(!cjk(hint), "palette hint: {hint}");
        }
        assert!(!cjk(&show_count(crate::i18n::Lang::En, 3, 506)));
        assert!(!cjk(&show_count(crate::i18n::Lang::En, 506, 506)));
    }

    /// The Hex, Imports, Exports and Output panes share plain data rows. They
    /// used to hard-code the dark listing's greys, which nearly vanished on the
    /// default light theme; both colours now follow the active palette.
    #[test]
    fn plain_row_colors_follow_the_active_palette() {
        for palette in [crate::theme::LIGHT, crate::theme::DARK] {
            let colors = row_colors(palette);
            assert_eq!(colors.text, palette.text);
            assert_eq!(colors.addr, palette.muted);
            for background in [palette.surface_0, palette.surface_2] {
                assert!(
                    contrast_ratio(colors.text, background) >= 7.0,
                    "row text {:#06x} on {background:#06x} is too faint",
                    colors.text
                );
                assert!(
                    contrast_ratio(colors.addr, background) >= 4.5,
                    "row address {:#06x} on {background:#06x} is too faint",
                    colors.addr
                );
            }
        }
        assert_ne!(
            row_colors(crate::theme::LIGHT).text,
            0xd4d4d4,
            "light rows must not reuse the dark listing's pale text grey"
        );
        assert_ne!(
            row_colors(crate::theme::LIGHT).addr,
            0x7f7f7f,
            "light addresses must not reuse the dark listing's mid grey"
        );
    }

    /// The AI sidebar used to hard-code the dark listing's colours (the
    /// assistant's answer was #d4d4d4), so answers nearly vanished on the
    /// default light theme. Message colours must follow the active palette
    /// and keep enough contrast for the 11.5px chat text on the dock surfaces.
    #[test]
    fn ai_message_colors_follow_the_active_palette() {
        use crate::theme::{DARK, LIGHT};
        use crate::workspace::AiRole;

        for palette in [LIGHT, DARK] {
            let user = ai_message_colors(AiRole::User, palette);
            let answer = ai_message_colors(AiRole::Assistant, palette);
            let tool = ai_message_colors(AiRole::Tool, palette);
            let thinking = ai_message_colors(AiRole::Thinking, palette);
            let error = ai_message_colors(AiRole::System, palette);

            assert_eq!(user.label, palette.accent);
            assert_eq!(user.text, palette.text);
            assert_eq!(answer.label, palette.text);
            assert_eq!(answer.text, palette.text);
            assert_eq!(tool.label, palette.muted);
            assert_eq!(tool.text, palette.muted);
            assert_eq!(thinking.label, palette.muted);
            assert_eq!(thinking.text, palette.muted);
            assert_eq!(error.label, palette.danger);
            assert_eq!(error.text, palette.danger);

            for background in [palette.surface_0, palette.surface_1, palette.surface_2] {
                for text in [user.text, answer.text] {
                    assert!(
                        contrast_ratio(text, background) >= 7.0,
                        "chat message text {text:#06x} on {background:#06x} is too faint"
                    );
                }
                for text in [tool.text, thinking.text, error.text] {
                    assert!(
                        contrast_ratio(text, background) >= 4.5,
                        "tool/error text {text:#06x} on {background:#06x} is too faint"
                    );
                }
            }
        }
        assert_ne!(
            ai_message_colors(AiRole::Assistant, LIGHT).text,
            0xd4d4d4,
            "light AI answers must not reuse the dark listing's pale grey"
        );
    }

    /// The MCP tool catalog used `surface_1` for odd rows — the same colour as the
    /// panel window behind it — so half the stripes merged into the background. Both
    /// row bands must differ from the panel and from each other, and carry readable text.
    #[test]
    fn mcp_tool_rows_stand_out_from_the_window_background() {
        use crate::theme::{DARK, LIGHT};

        for palette in [LIGHT, DARK] {
            let panel = palette.surface_1;
            let even = mcp_tool_row_background(palette, 0);
            let odd = mcp_tool_row_background(palette, 1);
            assert_eq!(even, palette.surface_2);
            assert_eq!(odd, palette.row_alt);
            assert_eq!(mcp_tool_row_background(palette, 2), even);
            assert_ne!(even, panel, "an even tool row must not match the window");
            assert_ne!(odd, panel, "an odd tool row must not match the window");
            assert_ne!(even, odd, "the alternating bands must be distinct");
            for background in [even, odd] {
                assert!(
                    contrast_ratio(palette.text, background) >= 7.0,
                    "tool text {:#06x} on {background:#06x} is too faint",
                    palette.text
                );
                assert!(
                    contrast_ratio(palette.muted, background) >= 4.5,
                    "tool description {:#06x} on {background:#06x} is too faint",
                    palette.muted
                );
            }
        }
    }

    /// A selected list row must keep its selection wash while the pointer is still
    /// resting on it. The ordinary hover background used to paint over it.
    #[test]
    fn selected_row_keeps_its_wash_while_hovered() {
        for palette in [crate::theme::LIGHT, crate::theme::DARK] {
            assert_eq!(
                selected_row_hover_background(palette, true),
                palette.selection
            );
            assert_eq!(
                selected_row_hover_background(palette, false),
                palette.surface_2
            );
            assert_ne!(
                selected_row_hover_background(palette, true),
                selected_row_hover_background(palette, false)
            );
        }
    }

    /// Pressing a Functions row (before releasing the mouse) selects it immediately,
    /// and the selection wash stays painted while the pointer is hovering over it.
    #[gpui_kit::test]
    fn functions_row_selects_on_press_and_stays_highlighted_under_the_pointer(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/x64/corpus.exe");
        let bytes = std::fs::read(&fixture).expect("fixture binary");
        let project = std::env::temp_dir().join(format!(
            "recraft-pane-function-press-{}.rcraft",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&project);
        recraft_core::Session::create(&project, &bytes, &mut |_, _| {}, &|| false)
            .expect("create project from binary");
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        let rows: Vec<(u64, String)> = (0..40)
            .map(|index| {
                (
                    0x140001000 + index as u64 * 0x30,
                    format!(
                        "sub_{:X} .text+{:x} 30",
                        0x140001000u64 + index as u64 * 0x30,
                        index * 0x30
                    ),
                )
            })
            .collect();
        workspace.update(cx, |workspace, _| {
            workspace.functions = Arc::new(rows);
        });
        let (handle, _pane) = open_pane(cx, workspace.clone(), Pane::Functions);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle.into(), cx);
        vcx.update(|window, cx| window.render_frame(cx));
        let target = 5usize;
        let position =
            vcx.update(|window, _| window.find(("function-row", target)).bounds().center());
        vcx.simulate_mouse_move(position, None, gpui_kit::Modifiers::none());
        vcx.update(|window, cx| window.render_frame(cx));
        let before_press = vcx.update(|_, cx| workspace.read(cx).function_cursor);
        assert!(
            before_press >= 40,
            "moving the pointer must not select before the press: {before_press}"
        );

        vcx.simulate_mouse_down(
            position,
            gpui_kit::MouseButton::Left,
            gpui_kit::Modifiers::none(),
        );
        // Still holding the button: already selected, as in the disassembly listing.
        assert_eq!(
            vcx.update(|_, cx| workspace.read(cx).function_cursor),
            target
        );
        vcx.update(|window, cx| window.render_frame(cx));
        let expected: gpui_kit::Background = rgb(crate::theme::selection()).into();
        let selected_under_pointer = vcx.update(|window, _| {
            let row = window.find(("function-row", target));
            let scale = window.scale_factor();
            let bounds = row.bounds();
            let washed = window.painted_quads().into_iter().any(|quad| {
                let quad_bounds = quad.bounds.map(|value| px(value.0 / scale));
                quad.background == expected
                    && quad_bounds.origin.x <= bounds.origin.x + px(300.0)
                    && quad_bounds.right() >= bounds.origin.x + px(300.0)
                    && quad_bounds.origin.y <= bounds.center().y
                    && quad_bounds.bottom() >= bounds.center().y
            });
            (row.selected(), washed)
        });
        assert_eq!(
            selected_under_pointer.0,
            Some(true),
            "the pressed row is marked selected"
        );
        assert!(
            selected_under_pointer.1,
            "the selection wash must survive the hover style while the pointer rests on the row"
        );
        vcx.simulate_mouse_up(
            position,
            gpui_kit::MouseButton::Left,
            gpui_kit::Modifiers::none(),
        );
        vcx.update(|window, cx| window.render_frame(cx));
        assert_eq!(
            vcx.update(|_, cx| workspace.read(cx).function_cursor),
            target
        );
        drop(vcx);
        let _ = std::fs::remove_file(&project);
    }

    /// The AI pane shows streamed reasoning in a collapsible block; its toolbar
    /// switch controls whether the next question asks for the reasoning pass.
    #[gpui_kit::test]
    fn ai_thinking_block_toggles_and_the_toolbar_switch_flips(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        cx.update(|cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.ai.status = crate::workspace::AiStatus::Ready;
                workspace.ai.messages = vec![
                    crate::workspace::AiMessage {
                        role: crate::workspace::AiRole::User,
                        text: "为什么？".to_owned(),
                        open: false,
                    },
                    crate::workspace::AiMessage {
                        role: crate::workspace::AiRole::Thinking,
                        text: "先检查导入表".to_owned(),
                        open: true,
                    },
                    crate::workspace::AiMessage {
                        role: crate::workspace::AiRole::Assistant,
                        text: "因为它调用了 CreateFileW。".to_owned(),
                        open: false,
                    },
                ];
                cx.notify();
            });
        });
        let (handle, _pane) = open_pane(cx, workspace.clone(), Pane::Ai);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(workspace.read(cx).ai.thinking, "thinking is on by default");
            assert!(
                window.try_find(("ai-thinking-body", 1usize)).is_some(),
                "an expanded thinking block renders its reasoning"
            );
            window.click(("ai-thinking-header", 1usize), cx);
            window.render_frame(cx);
            assert!(!workspace.read(cx).ai.messages[1].open);
            assert!(
                window.try_find(("ai-thinking-body", 1usize)).is_none(),
                "clicking the header folds the reasoning away"
            );
            window.click("ai-thinking-toggle", cx);
            assert!(!workspace.read(cx).ai.thinking);
            window.render_frame(cx);
            window.click("ai-thinking-toggle", cx);
            assert!(workspace.read(cx).ai.thinking);
        })
        .unwrap();
    }

    /// The reported bug: AI answers were plain painted divs, so dragging over
    /// them and pressing Ctrl+C did nothing. The message body is now a window
    /// text-selection participant backed by the real clipboard.
    #[gpui_kit::test]
    fn ai_answer_text_can_be_selected_and_copied(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        cx.update(|cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.ai.status = crate::workspace::AiStatus::Ready;
                workspace.ai.messages = vec![crate::workspace::AiMessage {
                    role: crate::workspace::AiRole::Assistant,
                    text: "答案第一行 copy me".to_owned(),
                    open: false,
                }];
                cx.notify();
            });
        });
        let (handle, _pane) = open_pane(cx, workspace.clone(), Pane::Ai);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let focus = workspace.read(cx).ai.focus.clone();
            window.focus(&focus, cx);
            window.render_frame(cx);
            let body = window.find(("ai-message-body", 0usize)).bounds();
            let y = body.origin.y + px(8.0);
            window.drag(
                gpui_kit::point(body.origin.x + px(1.0), y),
                gpui_kit::point(body.right() - px(1.0), y),
                cx,
            );
            window.render_frame(cx);
            let selected = gpui_kit::base::TextSelection::selected_text(window, cx);
            assert!(
                selected.contains("copy me"),
                "dragging over the answer selects its text: {selected:?}"
            );
            window.press("ctrl-c", cx);
            let copied = cx.read_from_clipboard().and_then(|item| item.text());
            assert!(
                copied
                    .as_deref()
                    .is_some_and(|text| text.contains("copy me")),
                "Ctrl+C copies the selected answer: {copied:?}"
            );
        })
        .unwrap();
    }

    /// AI answers are rendered as Markdown (the markup is formatting, not visible
    /// syntax), while the user's own message stays literal text.
    #[gpui_kit::test]
    fn ai_answers_render_markdown_instead_of_raw_markers(cx: &mut TestAppContext) {
        use crate::workspace::{AiMessage, AiRole};
        use gpui_kit::base::test_support::texts;

        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        cx.update(|cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.ai.status = crate::workspace::AiStatus::Ready;
                workspace.ai.messages = vec![AiMessage {
                    role: AiRole::Assistant,
                    text: concat!(
                        "## 结论\n\n",
                        "这里有 **粗体** 和 `inline_code`。\n\n",
                        "- 第一项\n",
                        "- 第二项\n\n",
                        "```rust\nfn main() { println!(\"hi\"); }\n```\n\n",
                        "[参考链接](https://example.com)\n"
                    )
                    .to_owned(),
                    open: false,
                }];
                cx.notify();
            });
        });
        let (handle, _pane) = open_pane(cx, workspace.clone(), Pane::Ai);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let snapshots = texts(window);
            let rendered: Vec<&str> = snapshots.iter().map(|text| text.text()).collect();
            assert!(
                rendered.contains(&"结论"),
                "the heading is painted as text: {rendered:?}"
            );
            for expected in ["粗体", "inline_code", "第一项", "第二项", "参考链接"] {
                assert!(
                    rendered.iter().any(|text| text.contains(expected)),
                    "{expected:?} should be painted: {rendered:?}"
                );
            }
            assert!(
                rendered
                    .iter()
                    .any(|text| text.contains("fn main() { println!(\"hi\"); }")),
                "the fenced code body is painted: {rendered:?}"
            );
            for marker in [
                "**粗体**",
                "`inline_code`",
                "```rust",
                "## 结论",
                "](https://",
            ] {
                assert!(
                    !rendered.iter().any(|text| text.contains(marker)),
                    "Markdown marker {marker:?} must not be painted literally: {rendered:?}"
                );
            }
        })
        .unwrap();
    }

    /// Every finalized non-empty AI answer gets its own DSH-style icon button
    /// under the answer. Copying keeps the complete Markdown verbatim, shows a
    /// one-second check mark without writing to the Output log, and ignores a
    /// second click while that check mark is already showing.
    #[gpui_kit::test]
    fn ai_answer_copy_button_copies_the_whole_matching_markdown(cx: &mut TestAppContext) {
        use crate::workspace::{AiMessage, AiRole};

        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        let first = "## 结论\n\n- **第一项**\n- `code`\n".to_owned();
        let second = "第二条回答\n\n```c\nreturn 0;\n```".to_owned();
        cx.update(|cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.ai.status = crate::workspace::AiStatus::Ready;
                workspace.ai.messages = vec![
                    AiMessage {
                        role: AiRole::User,
                        text: "请解释".to_owned(),
                        open: false,
                    },
                    AiMessage {
                        role: AiRole::Assistant,
                        text: first.clone(),
                        open: false,
                    },
                    AiMessage {
                        role: AiRole::Assistant,
                        text: second.clone(),
                        open: false,
                    },
                ];
                cx.notify();
            });
        });
        let (handle, _pane) = open_pane(cx, workspace.clone(), Pane::Ai);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle.into(), cx);
        vcx.update(|window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find(("ai-copy", 0usize)).is_none(),
                "user messages do not get an AI-answer copy button"
            );
            assert!(window.try_find(("ai-copy", 1usize)).is_some());
            assert!(window.try_find(("ai-copy", 2usize)).is_some());
            let first_button = window.find(("ai-copy", 1usize)).bounds();
            let first_body = window.find(("ai-message-body", 1usize)).bounds();
            assert_eq!(
                first_button.size,
                gpui_kit::size(px(24.0), px(24.0)),
                "the copy action is a compact icon button, not a labelled pill"
            );
            assert!(
                first_button.origin.y >= first_body.origin.y + first_body.size.height,
                "the copy action sits below the answer body: button {first_button:?}, body {first_body:?}"
            );
            assert_eq!(
                window.find_all_by_label("复制 AI 回答").len(),
                2,
                "both settled answers start with the copy label"
            );

            cx.write_to_clipboard(ClipboardItem::new_string("previous".to_owned()));
        });
        // Earlier answers reveal their copy action on hover, as in DSH.
        let first_position =
            vcx.update(|window, _| window.find(("ai-copy", 1usize)).bounds().center());
        vcx.simulate_mouse_move(first_position, None, gpui_kit::Modifiers::none());
        vcx.update(|window, cx| {
            window.render_frame(cx);
            window.click(("ai-copy", 1usize), cx);
            assert_eq!(
                cx.read_from_clipboard().and_then(|item| item.text()),
                Some(first.clone()),
                "copying the first answer keeps its Markdown formatting"
            );
            window.render_frame(cx);
            assert_eq!(
                window.find_all_by_label("已复制 AI 回答").len(),
                1,
                "the clicked answer switches to the copied label"
            );
            assert_eq!(
                window.find_all_by_label("复制 AI 回答").len(),
                1,
                "the other answer keeps its copy label"
            );

            // DSH ignores another click while the check mark is active.
            cx.write_to_clipboard(ClipboardItem::new_string("keep".to_owned()));
            window.click(("ai-copy", 1usize), cx);
            assert_eq!(
                cx.read_from_clipboard().and_then(|item| item.text()),
                Some("keep".to_owned()),
                "a click during the check-mark window must not overwrite the clipboard"
            );

            window.click(("ai-copy", 2usize), cx);
            assert_eq!(
                cx.read_from_clipboard().and_then(|item| item.text()),
                Some(second.clone()),
                "the second button copies the second answer, not the first"
            );
            window.render_frame(cx);
            assert_eq!(
                window.find_all_by_label("已复制 AI 回答").len(),
                2,
                "each answer keeps its own copy feedback"
            );
            assert!(
                window.find_all_by_label("复制 AI 回答").is_empty(),
                "both copied answers now show the copied label"
            );
            let log_zh = workspace.read(cx).log_rows(crate::i18n::Lang::Zh);
            let log_en = workspace.read(cx).log_rows(crate::i18n::Lang::En);
            assert!(
                !log_zh
                    .iter()
                    .any(|(_, line)| line.contains("已复制 AI 回答"))
            );
            assert!(
                !log_en
                    .iter()
                    .any(|(_, line)| line.contains("Copied AI answer"))
            );
        });

        advance_pane_clock(&mut vcx.cx, std::time::Duration::from_millis(999));
        vcx.update(|window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find_all_by_label("已复制 AI 回答").len(),
                2,
                "the check mark and copied label last a full second"
            );
        });

        advance_pane_clock(&mut vcx.cx, std::time::Duration::from_millis(1));
        vcx.update(|window, cx| {
            window.render_frame(cx);
            assert!(
                window.find_all_by_label("已复制 AI 回答").is_empty(),
                "the copied feedback clears after one second"
            );
            assert_eq!(
                window.find_all_by_label("复制 AI 回答").len(),
                2,
                "both buttons return to the copy label"
            );
        });
    }

    /// The streaming answer is not copyable until its final text arrives, while
    /// an earlier settled answer keeps its copy action during the follow-up.
    #[gpui_kit::test]
    fn ai_copy_button_waits_for_the_streamed_answer_to_finish(cx: &mut TestAppContext) {
        use crate::workspace::{AiEvent, AiMessage, AiRole, AiStatus};

        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        let (tx, rx) = std::sync::mpsc::channel();
        cx.update(|cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.ai.status = AiStatus::Ready;
                workspace.ai.messages = vec![
                    AiMessage {
                        role: AiRole::User,
                        text: "旧问题".to_owned(),
                        open: false,
                    },
                    AiMessage {
                        role: AiRole::Assistant,
                        text: "旧回答".to_owned(),
                        open: false,
                    },
                    AiMessage {
                        role: AiRole::User,
                        text: "新问题".to_owned(),
                        open: false,
                    },
                ];
                workspace.ai.busy = true;
                workspace.ai.status = AiStatus::Thinking;
                workspace.ai.events = Some(rx);
                cx.notify();
            });
        });
        let (handle, _pane) = open_pane(cx, workspace.clone(), Pane::Ai);
        let handle = handle.into();

        tx.send(AiEvent::Delta("流式片段".to_owned())).unwrap();
        cx.update(|cx| workspace.update(cx, |workspace, cx| workspace.poll_ai(cx)));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find(("ai-copy", 1usize)).is_some(),
                "an earlier settled answer keeps its copy action while a follow-up streams"
            );
            assert!(
                window.try_find(("ai-copy", 3usize)).is_none(),
                "a streaming answer has no whole-answer copy action yet"
            );
        })
        .unwrap();

        tx.send(AiEvent::Answer("最终回答".to_owned())).unwrap();
        cx.update(|cx| workspace.update(cx, |workspace, cx| workspace.poll_ai(cx)));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find(("ai-copy", 3usize)).is_some(),
                "the copy action appears once the answer is finalized"
            );
        })
        .unwrap();
    }

    /// The transcript used to render only the last 14 messages inside a clipped,
    /// non-scrollable column. Every message now takes part in a vertical scroll
    /// area: the newest one is in view first, the wheel reaches older history,
    /// streaming leaves a reader alone, and reaching the bottom pins it again.
    #[gpui_kit::test]
    fn ai_transcript_scrolls_history_and_follows_new_messages(cx: &mut TestAppContext) {
        use crate::workspace::{AiMessage, AiRole, AiStatus};

        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        cx.update(|cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.ai.status = AiStatus::Ready;
                workspace.ai.messages = (0..40)
                    .map(|index| AiMessage {
                        role: if index % 2 == 0 {
                            AiRole::User
                        } else {
                            AiRole::Assistant
                        },
                        text: format!("聊天记录 {index:02}"),
                        open: false,
                    })
                    .collect();
                cx.notify();
            });
        });
        let (handle, _pane) = open_pane(cx, workspace.clone(), Pane::Ai);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let scroll = workspace.read(cx).ai.chat_scroll.clone();
            let max = scroll.max_offset().y;
            assert!(max > px(0.0), "40 messages overflow the pane: {max:?}");
            assert!(
                (scroll.offset().y + max).as_f32().abs() <= 1.0,
                "the newest message starts in view: offset {:?}, max {max:?}",
                scroll.offset().y
            );
            // The old 14-message slice dropped everything before message 26.
            for index in [0usize, 13, 26, 39] {
                assert!(
                    window.try_find(("ai-message-row", index)).is_some(),
                    "message {index} is rendered instead of truncating the transcript"
                );
            }
            let oldest_before = window.find(("ai-message-row", 0usize)).bounds();

            // Wheel up: earlier history enters the viewport.
            window.scroll(
                "ai-messages",
                gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.0), px(180.0))),
                cx,
            );
            window.render_frame(cx);
            let reading_offset = scroll.offset().y;
            assert!(
                reading_offset + max > px(1.0),
                "the wheel releases the bottom pin: offset {reading_offset:?}, max {max:?}"
            );
            let oldest_after = window.find(("ai-message-row", 0usize)).bounds();
            assert!(
                oldest_after.origin.y > oldest_before.origin.y,
                "scrolling up reveals older history: {oldest_before:?} -> {oldest_after:?}"
            );

            // A streamed token grows the transcript while the reader is above the
            // bottom; their reading position must not be pulled back down.
            workspace.update(cx, |workspace, cx| {
                let newest = workspace.ai.messages.last_mut().unwrap();
                newest.text.push_str("，流式补充");
                cx.notify();
            });
            window.render_frame(cx);
            assert!(
                (scroll.offset().y - reading_offset).as_f32().abs() <= 1.0,
                "streaming keeps the reading offset: {:?} -> {:?}",
                reading_offset,
                scroll.offset().y
            );

            // Wheel back to the newest message, then append a final answer: the
            // bottom pin resumes and the new answer stays visible above the input.
            window.scroll(
                "ai-messages",
                gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.0), px(-5000.0))),
                cx,
            );
            window.render_frame(cx);
            let max_before_new = scroll.max_offset().y;
            assert!(
                (scroll.offset().y + max_before_new).as_f32().abs() <= 1.0,
                "wheel down reaches the bottom again: offset {:?}, max {max_before_new:?}",
                scroll.offset().y
            );
            workspace.update(cx, |workspace, cx| {
                workspace.ai.messages.push(AiMessage {
                    role: AiRole::Assistant,
                    text: "新的最终回答".to_owned(),
                    open: false,
                });
                cx.notify();
            });
            window.render_frame(cx);
            let max_after_new = scroll.max_offset().y;
            assert!(
                max_after_new > max_before_new,
                "the appended answer makes the transcript taller: {max_before_new:?} -> {max_after_new:?}"
            );
            assert!(
                (scroll.offset().y + max_after_new).as_f32().abs() <= 1.0,
                "a pinned transcript follows new messages: offset {:?}, max {max_after_new:?}",
                scroll.offset().y
            );
            let newest = window.find(("ai-message-row", 40usize)).bounds();
            let input = window.find("ai-input").bounds();
            assert!(
                newest.bottom() <= input.top(),
                "the new answer is visible above the prompt: {newest:?} vs {input:?}"
            );
        })
        .unwrap();
    }

    fn sample_strings() -> Arc<Vec<StringRow>> {
        Arc::new(vec![
            StringRow {
                addr: 0x1_4000_2000,
                segment: ".rdata".to_owned(),
                len: 0x14,
                enc: 0,
                text: "hello".to_owned(),
                overridden: false,
            },
            StringRow {
                addr: 0x1_4000_2020,
                segment: "HEADER".to_owned(),
                len: 0x2C,
                enc: recraft_analysis::STRING_ENC_UTF16LE,
                text: "%s(%d)".to_owned(),
                overridden: false,
            },
        ])
    }

    /// Number of caret bars the last completed frame painted.
    fn ai_caret_count(window: &Window) -> usize {
        window.find_all("text-caret").len()
    }

    /// The only caret in the last completed frame must sit inside `id`.
    fn assert_ai_caret_in(window: &Window, id: &'static str) {
        let carets = window.find_all("text-caret");
        assert_eq!(carets.len(), 1, "expected one caret, inside {id}");
        let caret = carets[0].bounds();
        let target = window.find(id).bounds();
        let inside_x = caret.origin.x >= target.origin.x
            && caret.origin.x + caret.size.width <= target.origin.x + target.size.width;
        let inside_y = caret.origin.y >= target.origin.y
            && caret.origin.y + caret.size.height <= target.origin.y + target.size.height;
        assert!(
            inside_x && inside_y,
            "caret {caret:?} must be painted inside {id} {target:?}"
        );
    }

    /// Let queued foreground work run, move the executor clock forward and let the
    /// timers that became due wake the view.
    fn advance_pane_clock(cx: &mut TestAppContext, duration: std::time::Duration) {
        cx.run_until_parked();
        cx.executor().advance_clock(duration);
        cx.run_until_parked();
    }

    /// Opens a window that renders one PaneView, the way the dock hosts it.
    fn open_pane(
        cx: &mut TestAppContext,
        workspace: Entity<Workspace>,
        pane: Pane,
    ) -> (
        gpui_kit::WindowHandle<gpui_kit::base::Root>,
        Entity<PaneView>,
    ) {
        let view = cx.update(|cx| cx.new(|cx| PaneView::new(pane, workspace, cx)));
        let handle = cx.update(|cx| {
            let bounds = gpui_kit::Bounds {
                origin: Default::default(),
                size: gpui_kit::size(px(900.0), px(600.0)),
            };
            let (window, _content) = gpui_kit::open_window(
                gpui_kit::WindowOptions {
                    window_bounds: Some(gpui_kit::WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |_window, _cx| view.clone(),
            )
            .expect("open test window");
            window.downcast::<gpui_kit::base::Root>().expect("Root")
        });
        (handle, view)
    }

    /// IDA's list-viewer quick filter is not a permanently active filter box:
    /// selecting the list leaves search idle, Ctrl+F or clicking the search box
    /// activates typing, and Esc clears the filter and hands the keyboard back.
    #[gpui_kit::test]
    fn list_search_waits_for_ctrl_f_or_click_and_esc_closes(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        cx.update(|cx| {
            workspace.update(cx, |workspace, _| {
                workspace.names = Arc::new(vec![
                    (0x1000, "main".to_owned()),
                    (0x2000, "printf".to_owned()),
                    (0x3000, "print_hex".to_owned()),
                ]);
            });
        });
        let (handle, pane) = open_pane(cx, workspace.clone(), Pane::Names);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("list-filter-list-names").focused(),
                Some(false),
                "the search box starts inactive"
            );
            // Selecting the pane, the way F3 or the View menu does, focuses the
            // list itself. Typing there must not silently start filtering.
            pane.update(cx, |pane, cx| pane.focus_content(window, cx));
            window.render_frame(cx);
            assert_eq!(
                window.find("list-filter-list-names").focused(),
                Some(false),
                "selecting a pane must not activate its search box"
            );
            window.input("printf", cx);
            assert_eq!(workspace.read(cx).filter_of("pane_names"), "");
            assert_eq!(workspace.read(cx).rows_for("pane_names").len(), 3);

            // Ctrl+F opens quick search and moves the keyboard into the box.
            window.press("ctrl-f", cx);
            assert_eq!(
                window.find("list-filter-list-names").focused(),
                Some(true),
                "Ctrl+F activates the search box"
            );
            window.input("print", cx);
            assert_eq!(workspace.read(cx).filter_of("pane_names"), "print");
            assert_eq!(workspace.read(cx).rows_for("pane_names").len(), 2);

            // Clicking a result row returns focus to the list. The filter stays
            // applied, but further typing in the list is not search input.
            window.click(("list-row", 0usize), cx);
            assert_eq!(
                window.find("list-filter-list-names").focused(),
                Some(false),
                "clicking the list leaves the search box"
            );
            window.input("zzz", cx);
            assert_eq!(workspace.read(cx).filter_of("pane_names"), "print");

            // Esc on the list clears an already-applied quick filter.
            window.press("escape", cx);
            assert_eq!(workspace.read(cx).filter_of("pane_names"), "");
            assert_eq!(workspace.read(cx).rows_for("pane_names").len(), 3);

            // Clicking the idle search box is the mouse activation path.
            window.click("list-filter-list-names", cx);
            assert_eq!(
                window.find("list-filter-list-names").focused(),
                Some(true),
                "clicking the search box activates it"
            );
            window.input("main", cx);
            assert_eq!(workspace.read(cx).filter_of("pane_names"), "main");
            assert_eq!(workspace.read(cx).rows_for("pane_names").len(), 1);

            // Esc clears and closes the active quick search.
            window.press("escape", cx);
            assert_eq!(workspace.read(cx).filter_of("pane_names"), "");
            assert_eq!(workspace.read(cx).rows_for("pane_names").len(), 3);
            assert_eq!(
                window.find("list-filter-list-names").focused(),
                Some(false),
                "Esc returns the keyboard to the list"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn strings_search_uses_the_same_explicit_activation(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        cx.update(|cx| {
            workspace.update(cx, |workspace, _| {
                workspace.strings_rows = sample_strings();
                workspace.strings_hide_header = false;
            });
        });
        let (handle, pane) = open_pane(cx, workspace.clone(), Pane::Strings);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            pane.update(cx, |pane, cx| pane.focus_content(window, cx));
            window.render_frame(cx);
            assert_eq!(
                window.find("list-filter-list-strings").focused(),
                Some(false)
            );
            window.input("hello", cx);
            assert_eq!(workspace.read(cx).filter_of("pane_strings"), "");
            assert!(window.try_find(("string-row", 1usize)).is_some());

            window.press("ctrl-f", cx);
            assert_eq!(
                window.find("list-filter-list-strings").focused(),
                Some(true)
            );
            window.input("hello", cx);
            assert_eq!(workspace.read(cx).filter_of("pane_strings"), "hello");
            assert!(window.try_find(("string-row", 0usize)).is_some());
            assert!(
                window.try_find(("string-row", 1usize)).is_none(),
                "an activated search hides the HEADER literal"
            );

            window.press("escape", cx);
            assert_eq!(workspace.read(cx).filter_of("pane_strings"), "");
            assert!(window.try_find(("string-row", 1usize)).is_some());
            assert_eq!(
                window.find("list-filter-list-strings").focused(),
                Some(false)
            );
        })
        .unwrap();
    }

    /// While auto-analysis runs on a fresh import there are no functions yet;
    /// the pane must say so instead of looking like a finished, empty project.
    #[gpui_kit::test]
    fn functions_pane_shows_analysis_progress_without_rows(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/x64/corpus.exe");
        let bytes = std::fs::read(&fixture).expect("fixture binary");
        let project = std::env::temp_dir().join(format!(
            "recraft-pane-analysing-{}.rcraft",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&project);
        recraft_core::Session::create(&project, &bytes, &mut |_, _| {}, &|| false)
            .expect("create project from binary");
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        assert!(
            cx.update(|cx| workspace.read(cx).functions.is_empty()),
            "the fixture starts without function rows"
        );
        workspace.update(cx, |workspace, cx| workspace.start_analysis(cx));
        let (handle, _pane) = open_pane(cx, workspace.clone(), Pane::Functions);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let placeholder = window
                .try_find("functions-analysing")
                .expect("the Functions pane shows the analysing placeholder");
            assert_eq!(placeholder.label(), Some("正在分析… 请稍候。"));
            assert!(
                window.try_find("list-functions-rows").is_none(),
                "no rows exist yet; the placeholder stands in for the list"
            );
        })
        .unwrap();
        // Drain the worker so the temporary project is not deleted under it.
        for _ in 0..500 {
            if !cx.update(|cx| workspace.read(cx).analysis_running()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            cx.update(|cx| {
                workspace.update(cx, |workspace, cx| workspace.poll_analysis(cx));
            });
        }
        assert!(
            !cx.update(|cx| workspace.read(cx).analysis_running()),
            "the analysis should finish within the loop"
        );
        let _ = std::fs::remove_file(&project);
    }

    #[test]
    fn string_rows_spell_idas_columns() {
        let rows = sample_strings();
        assert_eq!(rows[0].address_text(), ".rdata:0000000140002000");
        assert_eq!(rows[0].encoding_text(), "C");
        assert_eq!(rows[1].address_text(), "HEADER:0000000140002020");
        assert_eq!(rows[1].encoding_text(), "C16");
        let bare = StringRow {
            segment: String::new(),
            ..rows[0].clone()
        };
        assert_eq!(bare.address_text(), "0000000140002000");
    }

    #[gpui_kit::test]
    fn strings_pane_aligns_columns_and_rows_are_clickable(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        let rows = sample_strings();
        cx.update(|cx| {
            workspace.update(cx, |workspace, _| {
                workspace.strings_rows = rows.clone();
                // This test covers columns and clicks, including the HEADER row; the
                // default filter (`隐藏表头`) has its own test below.
                workspace.strings_hide_header = false;
            })
        });
        let (handle, _pane) = open_pane(cx, workspace.clone(), Pane::Strings);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let bounds = |id: (&'static str, usize)| window.find(id).bounds();
            let addr = bounds(("string-addr", 0));
            let len = bounds(("string-len", 0));
            let kind = bounds(("string-kind", 0));
            let text = bounds(("string-text", 0));
            assert!(
                addr.origin.x < len.origin.x && len.origin.x < kind.origin.x,
                "IDA's columns run address, length, type: {addr:?} {len:?} {kind:?}"
            );
            assert!(
                kind.origin.x + kind.size.width <= text.origin.x,
                "the literal follows the type column: {kind:?} {text:?}"
            );
            assert!(
                text.origin.x + text.size.width <= 900.0.into(),
                "the literal must stay inside the pane: {text:?}"
            );
            assert!(
                text.size.width > px(100.0),
                "the literal column keeps the remaining width: {text:?}"
            );
            // A click selects the row; a double click opens it in the listing.
            window.click(("string-row", 1usize), cx);
            assert_eq!(workspace.read(cx).strings_selected, Some(0x1_4000_2020));
            window.double_click(("string-row", 0usize), cx);
            assert_eq!(workspace.read(cx).strings_selected, Some(0x1_4000_2000));
            assert_eq!(
                workspace.read(cx).focus_request,
                Some(Pane::View),
                "double-clicking a string raises the listing tab"
            );
            // The filter narrows the list to the matching literal.
            workspace.update(cx, |workspace, cx| {
                workspace.set_filter("pane_strings", "hello".to_owned());
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.try_find(("string-row", 0usize)).is_some());
            assert!(
                window.try_find(("string-row", 1usize)).is_none(),
                "the filtered-out row must not paint"
            );
        })
        .unwrap();
    }

    /// Pressing a Strings row selects it immediately, and its selection wash
    /// survives the hover style while the pointer still rests on that row.
    #[gpui_kit::test]
    fn strings_row_selects_on_press_and_stays_highlighted_under_pointer(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        let rows = sample_strings();
        cx.update(|cx| {
            workspace.update(cx, |workspace, _| {
                workspace.strings_rows = rows.clone();
                workspace.strings_hide_header = false;
            })
        });
        let (handle, _pane) = open_pane(cx, workspace.clone(), Pane::Strings);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle.into(), cx);
        vcx.update(|window, cx| window.render_frame(cx));
        let target = 1usize;
        let target_addr = rows[target].addr;
        let position =
            vcx.update(|window, _| window.find(("string-row", target)).bounds().center());
        vcx.simulate_mouse_move(position, None, gpui_kit::Modifiers::none());
        vcx.update(|window, cx| window.render_frame(cx));
        assert_eq!(
            vcx.update(|_, cx| workspace.read(cx).strings_selected),
            None,
            "hovering must not select the row before the press"
        );

        vcx.simulate_mouse_down(
            position,
            gpui_kit::MouseButton::Left,
            gpui_kit::Modifiers::none(),
        );
        assert_eq!(
            vcx.update(|_, cx| workspace.read(cx).strings_selected),
            Some(target_addr),
            "the pressed Strings row is selected before the mouse is released"
        );
        vcx.update(|window, cx| window.render_frame(cx));
        let expected: gpui_kit::Background = rgb(crate::theme::selection()).into();
        let selected_under_pointer = vcx.update(|window, _| {
            let row = window.find(("string-row", target));
            let scale = window.scale_factor();
            let bounds = row.bounds();
            let washed = window.painted_quads().into_iter().any(|quad| {
                let quad_bounds = quad.bounds.map(|value| px(value.0 / scale));
                quad.background == expected
                    && quad_bounds.origin.x <= bounds.origin.x + px(300.0)
                    && quad_bounds.right() >= bounds.origin.x + px(300.0)
                    && quad_bounds.origin.y <= bounds.center().y
                    && quad_bounds.bottom() >= bounds.center().y
            });
            (row.selected(), washed)
        });
        assert_eq!(
            selected_under_pointer.0,
            Some(true),
            "the pressed Strings row is exposed as selected"
        );
        assert!(
            selected_under_pointer.1,
            "the selection wash must survive the hover style while the pointer rests on the row"
        );
        vcx.simulate_mouse_up(
            position,
            gpui_kit::MouseButton::Left,
            gpui_kit::Modifiers::none(),
        );
        vcx.update(|window, cx| window.render_frame(cx));
        assert_eq!(
            vcx.update(|_, cx| workspace.read(cx).strings_selected),
            Some(target_addr),
            "the row stays selected after the click completes"
        );
    }

    /// A restored function can be far down a long list; the pane scrolls its
    /// selected row into view instead of leaving the highlight off-screen.
    #[gpui_kit::test]
    fn functions_pane_reveals_the_restored_selection(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/x64/corpus.exe");
        let bytes = std::fs::read(&fixture).expect("fixture binary");
        let project = std::env::temp_dir().join(format!(
            "recraft-functions-reveal-{}.rcraft",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&project);
        recraft_core::Session::create(&project, &bytes, &mut |_, _| {}, &|| false)
            .expect("create project from binary");
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        let rows: Vec<(u64, String)> = (0..80)
            .map(|index| {
                (
                    0x1400_1000 + index as u64 * 0x30,
                    format!(
                        "sub_1400{:04x} .text+{:x} 30",
                        0x1000 + index * 0x30,
                        index * 0x30
                    ),
                )
            })
            .collect();
        cx.update(|cx| {
            workspace.update(cx, |workspace, _| {
                workspace.functions = Arc::new(rows);
                workspace.function_cursor = 60;
            });
        });
        let (handle, pane) = open_pane(cx, workspace.clone(), Pane::Functions);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle.into(), cx);
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            window.render_frame(cx);
            window.render_frame(cx);
        });
        let offset = vcx.update(|_, cx| pane.read(cx).functions_scroll.offset());
        assert!(
            offset.y < px(0.0),
            "the list scrolls down to the restored row: {offset:?}"
        );
        assert!(
            vcx.update(|window, _| window.try_find(("function-row", 60usize)).is_some()),
            "the restored function's row is visible after opening"
        );
        let _ = std::fs::remove_file(&project);
    }

    /// IDA's Functions window keeps the Function name column at the left and
    /// clips the later columns as it narrows. ReCraft used to give the name
    /// column `flex_1` while Segment/Offset/Length were fixed, so the name was
    /// the first thing to disappear. Keep the column fixed-width and let a
    /// horizontal wheel gesture bring the later columns into view instead.
    #[gpui_kit::test]
    fn functions_list_keeps_the_name_column_visible_when_narrow(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        // The Functions pane only shows the list when a session is mounted,
        // unlike Names/Strings whose rows are plain snapshots.
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/x64/corpus.exe");
        let bytes = std::fs::read(&fixture).expect("fixture binary");
        let project = std::env::temp_dir().join(format!(
            "recraft-functions-narrow-{}.rcraft",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&project);
        recraft_core::Session::create(&project, &bytes, &mut |_, _| {}, &|| false)
            .expect("create project from binary");
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        let rows: Vec<(u64, String)> = (0..40)
            .map(|index| {
                let name = if index == 0 {
                    "main".to_owned()
                } else {
                    format!("sub_1400{:04x}", 0x1000 + index * 0x30)
                };
                (
                    0x140001000 + index as u64 * 0x30,
                    format!("{name} .text+{:x} {:x}", 0x10 + index * 0x30, 0x30),
                )
            })
            .collect();
        cx.update(|cx| {
            workspace.update(cx, |workspace, _| {
                workspace.functions = Arc::new(rows);
            });
        });
        let (handle, pane) = open_pane(cx, workspace.clone(), Pane::Functions);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle.into(), cx);
        // Narrow enough that the old flex row squeezed the name to nothing.
        vcx.simulate_resize(gpui_kit::size(px(200.0), px(480.0)));
        vcx.run_until_parked();
        vcx.update(|window, cx| window.render_frame(cx));

        let window_bounds = vcx.update(|window, _| window.bounds());
        let pane_right = window_bounds.origin.x + window_bounds.size.width;
        let name = vcx.update(|window, _| window.find(("function-name", 0usize)).bounds());
        let segment = vcx.update(|window, _| window.find(("function-segment", 0usize)).bounds());
        let header_name = vcx.update(|window, _| window.find("functions-header-name").bounds());
        let header_segment =
            vcx.update(|window, _| window.find("functions-header-segment").bounds());

        assert!(
            name.size.width >= px(FUNCTION_NAME_W - 1.0),
            "the function name keeps its full IDA column width at a 200px pane: {name:?}"
        );
        assert!(
            name.origin.x >= window_bounds.origin.x && name.origin.x + px(120.0) < pane_right,
            "the function name is the visible column when the pane narrows: {name:?}"
        );
        assert!(
            segment.origin.x >= pane_right,
            "the later columns are clipped to the right instead of squeezing the name: \
             pane ends at {pane_right:?}, segment is {segment:?}"
        );
        assert!(
            (name.origin.x - header_name.origin.x).abs() <= px(1.0),
            "header and rows start at the same x: {name:?} {header_name:?}"
        );
        assert!(
            header_segment.origin.x >= pane_right,
            "the header's later columns are clipped with their rows: {header_segment:?}"
        );

        // Shift+wheel is a horizontal scroll delta on Windows. At the left
        // edge it only moves the columns sideways: the name scrolls out and
        // Segment comes into the viewport, with the header following it.
        vcx.simulate_event(gpui_kit::ScrollEvent {
            position: name.center(),
            delta: gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(-120.0), px(0.0))),
            ..Default::default()
        });
        vcx.update(|window, cx| window.render_frame(cx));
        let after = vcx.update(|_, cx| pane.read(cx).functions_scroll.offset());
        assert!(
            after.x <= px(-119.0) && after.x >= px(-121.0),
            "the horizontal gesture scrolls the list horizontally: {after:?}"
        );
        let scrolled_name = vcx.update(|window, _| window.find(("function-name", 0usize)).bounds());
        let scrolled_segment =
            vcx.update(|window, _| window.find(("function-segment", 0usize)).bounds());
        let scrolled_header = vcx.update(|window, _| window.find("functions-header-name").bounds());
        assert!(
            (scrolled_name.origin.x - (name.origin.x + after.x)).abs() <= px(1.0),
            "the row moves by the horizontal scroll offset: {scrolled_name:?} vs {name:?} + {after:?}"
        );
        assert!(
            (scrolled_header.origin.x - scrolled_name.origin.x).abs() <= px(1.0),
            "the header follows the horizontal scroll: {scrolled_header:?} {scrolled_name:?}"
        );
        assert!(
            scrolled_segment.origin.x < pane_right,
            "scrolling right brings the later columns into view: {scrolled_segment:?}"
        );

        // A plain vertical wheel must still scroll the rows (forwarded from
        // the old vertical-only uniform list), not pan horizontally.
        vcx.simulate_event(gpui_kit::ScrollEvent {
            position: gpui_kit::point(px(60.0), px(200.0)),
            delta: gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.0), px(-80.0))),
            ..Default::default()
        });
        vcx.update(|window, cx| window.render_frame(cx));
        let vertical = vcx.update(|_, cx| pane.read(cx).functions_scroll.offset());
        assert!(
            vertical.y <= px(-79.0),
            "a plain wheel still scrolls the rows vertically: {vertical:?}"
        );
        assert!(
            (vertical.x - after.x).abs() <= px(1.0),
            "the vertical wheel leaves the horizontal offset alone: {vertical:?} vs {after:?}"
        );
        let _ = std::fs::remove_file(&project);
    }

    /// `隐藏表头` is on by default; the footer toggle brings HEADER rows back.
    #[gpui_kit::test]
    fn strings_hide_header_toggle_filters_metadata_rows(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        let rows = sample_strings();
        cx.update(|cx| {
            workspace.update(cx, |workspace, _| {
                workspace.strings_rows = rows.clone();
            })
        });
        let (handle, _pane) = open_pane(cx, workspace.clone(), Pane::Strings);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find(("string-row", 0usize)).is_some());
            assert!(
                window.try_find(("string-row", 1usize)).is_none(),
                "HEADER rows are hidden by default"
            );
            window.click("strings-hide-header", cx);
            window.render_frame(cx);
            assert!(
                window.try_find(("string-row", 1usize)).is_some(),
                "the toggle shows the HEADER row"
            );
        })
        .unwrap();
    }

    /// The edit bar is pre-filled from the row; `Esc` closes it without touching the table.
    #[gpui_kit::test]
    fn string_edit_bar_prefills_and_escape_cancels(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        cx.update(|cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.strings_rows = sample_strings();
                workspace.open_string_edit(0x1_4000_2000, "hello".to_owned(), cx);
            })
        });
        let focus = cx.update(|cx| workspace.read(cx).string_edit_focus.clone());
        let (handle, _pane) = open_pane(cx, workspace.clone(), Pane::Strings);
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            assert!(window.try_find("string-edit-bar").is_some());
            window.press("escape", cx);
        })
        .unwrap();
        assert!(
            cx.update(|cx| workspace.read(cx).string_edit.is_none()),
            "Esc closes the bar"
        );
    }

    /// Pinyin composition is previewed without filtering; the committed Chinese
    /// text reaches every pane-owned inline editor through the IME handler.
    #[gpui_kit::test]
    fn ime_composition_enters_chinese_into_pane_editors(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        cx.update(|cx| {
            workspace.update(cx, |workspace, _| {
                workspace.names = Arc::new(vec![
                    (0x1000, "主函数".to_owned()),
                    (0x2000, "helper".to_owned()),
                ]);
                workspace.strings_rows = sample_strings();
            });
        });

        // List search: the submitted composition becomes the filter.
        let (handle, pane) = open_pane(cx, workspace.clone(), Pane::Names);
        let search_focus = pane.read_with(cx, |pane, _| pane.search_focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.focus(&search_focus, cx);
            window.render_frame(cx);
            let bounds = window.find("list-filter-list-names").bounds();
            let mut input = gpui_kit::test::TestInput::new(
                gpui_kit::ElementInputHandler::new(bounds, pane.clone()),
                window,
            );
            input.compose_text(None, "zhu", None, cx);
            assert_eq!(pane.read(cx).ime_marked.as_deref(), Some("zhu"));
            assert_eq!(workspace.read(cx).filter_of("pane_names"), "");
            input.compose_text(None, "zhuc", None, cx);
            assert_eq!(pane.read(cx).ime_marked.as_deref(), Some("zhuc"));
            input.commit_text("主", cx);
            assert_eq!(pane.read(cx).ime_marked, None);
            assert_eq!(workspace.read(cx).filter_of("pane_names"), "主");
            input.commit_text("函数", cx);
            assert_eq!(workspace.read(cx).rows_for("pane_names").len(), 1);
        })
        .unwrap();

        // What production Windows does: WM_CHAR/IME reaches the installed handler.
        cx.update_window(handle.into(), |_, window, cx| {
            window.press("escape", cx);
            window.press("ctrl-f", cx);
            window.input("中文", cx);
            assert_eq!(workspace.read(cx).filter_of("pane_names"), "中文");
        })
        .unwrap();

        // String edit bar.
        cx.update(|cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.open_string_edit(0x1_4000_2000, "旧".to_owned(), cx);
            });
        });
        let (handle, _pane) = open_pane(cx, workspace.clone(), Pane::Strings);
        let edit_focus = cx.update(|cx| workspace.read(cx).string_edit_focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.focus(&edit_focus, cx);
            window.render_frame(cx);
            window.input("中文", cx);
            let text = workspace
                .read(cx)
                .string_edit
                .as_ref()
                .map(|draft| draft.text.clone());
            assert_eq!(text.as_deref(), Some("旧中文"));
        })
        .unwrap();

        // AI prompt.
        let (handle, _pane) = open_pane(cx, workspace.clone(), Pane::Ai);
        let ai_focus = cx.update(|cx| workspace.read(cx).ai.focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.focus(&ai_focus, cx);
            window.render_frame(cx);
            window.input("请解释", cx);
            assert_eq!(workspace.read(cx).ai.input, "请解释");
        })
        .unwrap();
        // Struct creation form (its focus is the PaneView's own handle).
        cx.update(|cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.struct_draft = Some(crate::workspace::StructDraft::with_defaults());
                cx.notify();
            });
        });
        let (handle, pane) = open_pane(cx, workspace.clone(), Pane::Structs);
        let struct_focus = cx.update(|cx| pane.read(cx).focus_handle(cx));
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.focus(&struct_focus, cx);
            window.render_frame(cx);
            window.input("测试", cx);
            let name = workspace
                .read(cx)
                .struct_draft
                .as_ref()
                .map(|draft| draft.name.clone());
            assert_eq!(name.as_deref(), Some("测试"));
        })
        .unwrap();
    }

    /// The AI pane keeps showing the conversation; its gear and status line only ask
    /// the shell to open the settings window.
    #[gpui_kit::test]
    fn the_ai_pane_gear_and_status_line_ask_for_the_settings_window(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        let (handle, _pane) = open_pane(cx, workspace.clone(), Pane::Ai);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("ai-settings-open").is_some());
            assert!(window.try_find("ai-input").is_some());
            window.click("ai-settings-open", cx);
            assert!(workspace.read(cx).request_ai_window);
            workspace.update(cx, |workspace, cx| {
                workspace.request_ai_window = false;
                cx.notify();
            });
            window.render_frame(cx);
            window.click("ai-status", cx);
            assert!(
                workspace.read(cx).request_ai_window,
                "the status line is a second way into the settings"
            );
            // The pane still renders the chat input, not a settings form inside the dock.
            assert!(window.try_find("ai-input").is_some());
        })
        .unwrap();
    }

    /// With no project open the assistant cannot answer, so the sidebar offers
    /// the two ways to open one and an ask keeps the draft instead of sending.
    #[gpui_kit::test]
    fn ai_pane_without_project_prompts_to_open_a_file_or_project(cx: &mut TestAppContext) {
        use crate::workspace::{AiStatus, WelcomeRequest};

        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        let (handle, _pane) = open_pane(cx, workspace.clone(), Pane::Ai);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("ai-needs-project").label(),
                Some("请先打开一个文件或项目")
            );
            assert!(window.try_find("ai-open-file").is_some());
            assert!(window.try_find("ai-open-project").is_some());

            // Asking without a project keeps the draft and leaves the prompt up.
            window.click("ai-input", cx);
            window.input("这个函数做什么？", cx);
            window.press("enter", cx);
            window.render_frame(cx);
            assert_eq!(workspace.read(cx).ai.status, AiStatus::NoProject);
            assert_eq!(workspace.read(cx).ai.input, "这个函数做什么？");
            assert!(workspace.read(cx).ai.messages.is_empty());
            assert!(window.try_find("ai-needs-project").is_some());

            window.click("ai-open-file", cx);
            assert_eq!(
                workspace.read(cx).pending_request,
                Some(WelcomeRequest::ImportFile),
                "Open file must reach the shell's import dialog"
            );
            workspace.update(cx, |workspace, cx| {
                workspace.pending_request = None;
                cx.notify();
            });
            window.render_frame(cx);
            window.click("ai-open-project", cx);
            assert_eq!(
                workspace.read(cx).pending_request,
                Some(WelcomeRequest::OpenProject),
                "Open project must reach the shell's project dialog"
            );
        })
        .unwrap();
    }

    /// Once a project is open the sidebar is the normal chat again: the prompt
    /// and its buttons are gone and the empty transcript explains what to ask.
    #[gpui_kit::test]
    fn ai_pane_with_project_open_hides_the_open_file_or_project_prompt(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/x64/corpus.exe");
        let bytes = std::fs::read(&fixture).expect("fixture binary");
        let project = std::env::temp_dir().join(format!(
            "recraft-ai-open-prompt-{}.rcraft",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&project);
        recraft_core::Session::create(&project, &bytes, &mut |_, _| {}, &|| false)
            .expect("create project from binary");
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        // Pin a configured provider: this test is about the project prompt, not about
        // whatever ai-settings.json the machine running the tests happens to have.
        workspace.update(cx, |workspace, cx| {
            workspace.ai.configured = true;
            workspace.ai.status = crate::workspace::AiStatus::Ready;
            cx.notify();
        });
        let (handle, _pane) = open_pane(cx, workspace.clone(), Pane::Ai);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("ai-needs-project").is_none());
            assert!(window.try_find("ai-needs-config").is_none());
            assert!(window.try_find("ai-open-file").is_none());
            assert!(window.try_find("ai-open-project").is_none());
        })
        .unwrap();
        let _ = std::fs::remove_file(&project);
        let _ = std::fs::remove_file(project.with_extension("rcraft-shm"));
        let _ = std::fs::remove_file(project.with_extension("rcraft-wal"));
    }

    /// Without an enabled provider the sidebar offers the setup window, and asking
    /// (Enter or Analyze) keeps the draft instead of sending it to a provider that can
    /// only fail with "does not support tool calls".
    #[gpui_kit::test]
    fn ai_pane_without_provider_prompts_for_setup_and_keeps_the_draft(cx: &mut TestAppContext) {
        use crate::workspace::AiStatus;

        cx.update(gpui_kit::init);
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/x64/corpus.exe");
        let bytes = std::fs::read(&fixture).expect("fixture binary");
        let project = std::env::temp_dir().join(format!(
            "recraft-ai-needs-config-{}.rcraft",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&project);
        recraft_core::Session::create(&project, &bytes, &mut |_, _| {}, &|| false)
            .expect("create project from binary");
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        workspace.update(cx, |workspace, cx| {
            workspace.ai.configured = false;
            workspace.ai.status = AiStatus::Disabled;
            cx.notify();
        });
        let (handle, _pane) = open_pane(cx, workspace.clone(), Pane::Ai);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("ai-needs-project").is_none());
            assert_eq!(
                window.find("ai-needs-config").label(),
                Some("尚未配置 AI 助手")
            );

            // The notice's button opens the settings window.
            window.click("ai-open-settings", cx);
            assert!(workspace.read(cx).request_ai_window);
            workspace.update(cx, |workspace, cx| {
                workspace.request_ai_window = false;
                cx.notify();
            });
            window.render_frame(cx);

            // Enter keeps the question in the prompt: no user bubble, no error bubble,
            // no worker, and the state stays on the setup hint.
            window.click("ai-input", cx);
            window.input("这个函数做什么？", cx);
            window.press("enter", cx);
            window.render_frame(cx);
            assert_eq!(workspace.read(cx).ai.status, AiStatus::Disabled);
            assert_eq!(workspace.read(cx).ai.input, "这个函数做什么？");
            assert!(workspace.read(cx).ai.messages.is_empty());
            assert!(!workspace.read(cx).ai.busy);
            assert!(workspace.read(cx).ai.events.is_none());

            // Analyze is an ask too: it must not replace the draft with its canned
            // question while no provider is configured.
            window.click("ai-analyze", cx);
            window.render_frame(cx);
            assert_eq!(workspace.read(cx).ai.input, "这个函数做什么？");
            assert!(workspace.read(cx).ai.messages.is_empty());

            // Saving an enabled provider from the settings window lifts the notice.
            workspace.update(cx, |workspace, cx| {
                workspace.ai.configured = true;
                workspace.ai.status = AiStatus::Ready;
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.try_find("ai-needs-config").is_none());
            assert!(window.try_find("ai-open-settings").is_none());
        })
        .unwrap();
        let _ = std::fs::remove_file(&project);
        let _ = std::fs::remove_file(project.with_extension("rcraft-shm"));
        let _ = std::fs::remove_file(project.with_extension("rcraft-wal"));
    }

    /// The AI prompt is a multiline editor: pasted newlines and tabs survive,
    /// editing happens at the caret, undo/redo covers an insert as one edit, and
    /// Esc clears the field.
    #[gpui_kit::test]
    fn ai_prompt_pastes_multiline_text_and_edits_at_the_caret(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        let (handle, pane) = open_pane(cx, workspace.clone(), Pane::Ai);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click("ai-input", cx);
            window.render_frame(cx);
            assert!(workspace.read(cx).ai.focus.is_focused(window));

            cx.write_to_clipboard(ClipboardItem::new_string("请解释\r\n这个\t函数".to_owned()));
            window.press("ctrl-v", cx);
            assert_eq!(workspace.read(cx).ai.input, "请解释\n这个\t函数");
            assert_eq!(
                pane.read(cx).ai_input.selection(),
                crate::text_input::Selection::collapsed("请解释\n这个\t函数".len()),
                "pasting puts the caret after the inserted text"
            );

            // Home goes to the start of the caret's logical line, not the field's.
            window.press("home", cx);
            assert_eq!(
                pane.read(cx).ai_input.selection(),
                crate::text_input::Selection::collapsed("请解释\n".len())
            );
            window.press("right", cx);
            window.input("一下", cx);
            assert_eq!(workspace.read(cx).ai.input, "请解释\n这一下个\t函数");

            // Ctrl+A selects the whole prompt; pasting replaces that selection.
            window.press("ctrl-a", cx);
            cx.write_to_clipboard(ClipboardItem::new_string("新的问题\n第二行".to_owned()));
            window.press("ctrl-v", cx);
            assert_eq!(workspace.read(cx).ai.input, "新的问题\n第二行");

            // Undo/redo cover the paste as one edit; Ctrl+C copies the selection.
            window.press("ctrl-z", cx);
            assert_eq!(workspace.read(cx).ai.input, "请解释\n这一下个\t函数");
            window.press("ctrl-y", cx);
            assert_eq!(workspace.read(cx).ai.input, "新的问题\n第二行");
            window.press("ctrl-a", cx);
            window.press("ctrl-c", cx);
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("新的问题\n第二行")
            );

            // Esc clears the field, and a workspace change is adopted by the editor.
            window.press("escape", cx);
            assert_eq!(workspace.read(cx).ai.input, "");
            workspace.update(cx, |workspace, cx| {
                workspace.ai.input = "外部填入".to_owned();
                cx.notify();
            });
            window.render_frame(cx);
            window.press("end", cx);
            window.press("backspace", cx);
            assert_eq!(workspace.read(cx).ai.input, "外部填");
        })
        .unwrap();
    }

    /// Chat shortcuts: Enter sends the whole multiline question, Ctrl+Enter is
    /// the second send chord, and Shift+Enter inserts a line break. Up/Down move
    /// across logical lines.
    #[gpui_kit::test]
    fn ai_prompt_enter_sends_and_shift_enter_breaks_the_line(cx: &mut TestAppContext) {
        use crate::workspace::AiStatus;

        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        // Pin the idle state: whether a fresh workspace starts Disabled or Ready depends
        // on the machine's ai-settings.json, and this test is about the key chords.
        workspace.update(cx, |workspace, cx| {
            workspace.ai.configured = false;
            workspace.ai.status = AiStatus::Disabled;
            cx.notify();
        });
        let (handle, pane) = open_pane(cx, workspace.clone(), Pane::Ai);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click("ai-input", cx);

            window.input("第一行", cx);
            window.press("shift-enter", cx);
            window.input("第二行", cx);
            window.press("shift-enter", cx);
            window.input("第三行", cx);
            assert_eq!(workspace.read(cx).ai.input, "第一行\n第二行\n第三行");
            assert_eq!(
                workspace.read(cx).ai.status,
                AiStatus::Disabled,
                "Shift+Enter only edits the prompt; it must not ask"
            );
            assert!(workspace.read(cx).ai.messages.is_empty());

            // Even when an ask would change the observable status, Shift+Enter
            // appends a newline and leaves the status alone.
            workspace.update(cx, |workspace, cx| {
                workspace.ai.status = AiStatus::Ready;
                cx.notify();
            });
            window.press("shift-enter", cx);
            assert_eq!(workspace.read(cx).ai.input, "第一行\n第二行\n第三行\n");
            assert_eq!(
                workspace.read(cx).ai.status,
                AiStatus::Ready,
                "Shift+Enter neither sends nor touches the ask status"
            );
            window.press("backspace", cx);
            assert_eq!(workspace.read(cx).ai.input, "第一行\n第二行\n第三行");

            // Up moves to the same column on the previous logical line.
            window.press("up", cx);
            assert_eq!(
                pane.read(cx).ai_input.selection(),
                crate::text_input::Selection::collapsed("第一行\n第二行".len())
            );
            window.press("up", cx);
            assert_eq!(
                pane.read(cx).ai_input.selection(),
                crate::text_input::Selection::collapsed("第一行".len())
            );
            window.press("down", cx);
            window.press("home", cx);
            assert_eq!(
                pane.read(cx).ai_input.selection(),
                crate::text_input::Selection::collapsed("第一行\n".len())
            );

            // Ctrl+Enter sends the whole text as one question. With no project
            // open the ask is refused, which is the observable send attempt here.
            workspace.update(cx, |workspace, cx| {
                workspace.ai.status = AiStatus::Ready;
                cx.notify();
            });
            window.press("ctrl-enter", cx);
            assert_eq!(workspace.read(cx).ai.status, AiStatus::NoProject);
            assert_eq!(
                workspace.read(cx).ai.input,
                "第一行\n第二行\n第三行",
                "a refused ask keeps the draft"
            );
            assert!(workspace.read(cx).ai.messages.is_empty());

            // Plain Enter is the primary send key.
            workspace.update(cx, |workspace, cx| {
                workspace.ai.status = AiStatus::Ready;
                cx.notify();
            });
            window.press("enter", cx);
            assert_eq!(
                workspace.read(cx).ai.status,
                AiStatus::NoProject,
                "plain Enter asks with the whole draft"
            );
            assert_eq!(
                workspace.read(cx).ai.input,
                "第一行\n第二行\n第三行",
                "Enter must not append a newline"
            );
            assert!(workspace.read(cx).ai.messages.is_empty());

            // Ctrl+Shift+Enter keeps sending, like Ctrl+Enter.
            workspace.update(cx, |workspace, cx| {
                workspace.ai.status = AiStatus::Ready;
                cx.notify();
            });
            window.press("ctrl-shift-enter", cx);
            assert_eq!(workspace.read(cx).ai.status, AiStatus::NoProject);
            assert_eq!(workspace.read(cx).ai.input, "第一行\n第二行\n第三行");
        })
        .unwrap();
    }

    /// The prompt box grows with its rows up to the cap, then keeps a fixed
    /// viewport and scrolls with the caret. Soft-wrapped long lines count as rows.
    #[gpui_kit::test]
    fn ai_prompt_grows_then_scrolls_to_keep_the_caret_visible(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        let (handle, pane) = open_pane(cx, workspace.clone(), Pane::Ai);
        cx.update_window(handle.into(), |_, window, cx| {
            // First frame measures the column; the second wraps at that width.
            window.render_frame(cx);
            window.render_frame(cx);
            let single = window.find("ai-input").bounds().size.height;
            assert!(
                pane.read(cx).ai_wrap_width > 1.0,
                "prepaint captured the text column's real width"
            );

            cx.write_to_clipboard(ClipboardItem::new_string("一\n二\n三".to_owned()));
            window.click("ai-input", cx);
            window.press("ctrl-v", cx);
            window.render_frame(cx);
            let three = window.find("ai-input").bounds().size.height;
            assert_eq!(
                three.as_f32(),
                single.as_f32() + 2.0 * AI_INPUT_LINE_H,
                "each new logical line adds one {AI_INPUT_LINE_H}px row"
            );

            // Ten rows: the viewport stops growing at the six-row cap.
            let long: String = (0..10)
                .map(|row| format!("第{row}行"))
                .collect::<Vec<_>>()
                .join("\n");
            workspace.update(cx, |workspace, cx| {
                workspace.ai.input = long.clone();
                cx.notify();
            });
            window.render_frame(cx);
            window.render_frame(cx);
            let capped = window.find("ai-input").bounds().size.height;
            assert_eq!(
                capped.as_f32(),
                single.as_f32() + (AI_INPUT_MAX_ROWS - 1) as f32 * AI_INPUT_LINE_H,
                "the box grows only up to {AI_INPUT_MAX_ROWS} rows"
            );
            let viewport = window.find("ai-input-viewport").bounds();
            assert_eq!(
                viewport.size.height.as_f32(),
                AI_INPUT_MAX_ROWS as f32 * AI_INPUT_LINE_H
            );
            let scroll = pane.read(cx).ai_input_scroll.clone();
            assert_eq!(
                scroll.offset().y.as_f32(),
                0.0,
                "a fresh draft starts at the top"
            );

            // Caret is at the end (row 9). The first Up lands on row 8, below the
            // six visible rows, so the viewport scrolls just enough to reveal it;
            // the second Up lands on row 7, which that viewport already shows.
            window.press("up", cx);
            window.press("up", cx);
            let offset = scroll.offset().y.as_f32();
            assert_eq!(
                offset,
                -3.0 * AI_INPUT_LINE_H,
                "rows 3..8 are visible so the caret on row 7 stays in view"
            );
            window.render_frame(cx);
            assert_eq!(
                window.find("ai-input").bounds().size.height.as_f32(),
                capped.as_f32(),
                "scrolling moves the rows, not the box height"
            );

            // Walking back up to the first row returns the viewport to the top.
            for _ in 0..8 {
                window.press("up", cx);
            }
            assert_eq!(scroll.offset().y.as_f32(), 0.0);
            // Deleting the long draft (Esc clears) shrinks the box back to one row.
            window.press("escape", cx);
            window.render_frame(cx);
            assert_eq!(
                window.find("ai-input").bounds().size.height.as_f32(),
                single.as_f32()
            );

            // A single long line soft-wraps at the column width and grows the box.
            let wrapped_text = "长".repeat(400);
            cx.write_to_clipboard(ClipboardItem::new_string(wrapped_text));
            window.click("ai-input", cx);
            window.press("ctrl-v", cx);
            window.render_frame(cx);
            let wrapped = window.find("ai-input").bounds().size.height;
            assert!(
                wrapped.as_f32() > single.as_f32(),
                "a wrapped line occupies more than one row: {single:?} -> {wrapped:?}"
            );
            assert!(
                wrapped.as_f32() <= capped.as_f32(),
                "wrapped rows obey the same cap: {wrapped:?} <= {capped:?}"
            );
        })
        .unwrap();
    }

    /// The prompt's IME preview sits at the caret (not only at the tail) and the
    /// platform-facing ranges count UTF-16 units even after CJK text.
    #[gpui_kit::test]
    fn ai_prompt_ime_composes_at_the_caret_with_utf16_ranges(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        workspace.update(cx, |workspace, cx| {
            workspace.ai.input = "你ab".to_owned();
            cx.notify();
        });
        let (handle, pane) = open_pane(cx, workspace.clone(), Pane::Ai);
        let focus = cx.update(|cx| workspace.read(cx).ai.focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("left", cx);
            assert_eq!(pane.read(cx).ai_input.selection().caret, 4);

            {
                let bounds = window.find("ai-input").bounds();
                let mut input = gpui_kit::test::TestInput::new(
                    gpui_kit::ElementInputHandler::new(bounds, pane.clone()),
                    window,
                );
                input.compose_text(None, "ni", None, cx);
                assert_eq!(pane.read(cx).ai_input.marked(), Some("ni"));
                assert_eq!(pane.read(cx).ai_input.view_text(), "你anib");
                assert_eq!(
                    workspace.read(cx).ai.input,
                    "你ab",
                    "an uncommitted preview is not in the committed prompt"
                );
                assert_eq!(
                    input.marked_text_range(cx),
                    Some(2..4),
                    "the 你 before the caret counts as two UTF-16 units"
                );
                assert_eq!(input.selected_text_range(cx).unwrap().range, 4..4);

                input.commit_text("你", cx);
                assert_eq!(pane.read(cx).ai_input.marked(), None);
                assert_eq!(pane.read(cx).ai_input.view_text(), "你a你b");
                assert_eq!(workspace.read(cx).ai.input, "你a你b");
                assert_eq!(
                    pane.read(cx).ai_input.selection(),
                    crate::text_input::Selection::collapsed("你a你".len())
                );
                assert_eq!(
                    input.selected_text_range(cx).unwrap().range,
                    3..3,
                    "the committed caret is reported in UTF-16 units"
                );
            }

            window.press("left", cx);
            window.input("X", cx);
            assert_eq!(workspace.read(cx).ai.input, "你aX你b");

            window.press("ctrl-a", cx);
            {
                let bounds = window.find("ai-input").bounds();
                let mut input = gpui_kit::test::TestInput::new(
                    gpui_kit::ElementInputHandler::new(bounds, pane.clone()),
                    window,
                );
                assert_eq!(input.selected_text_range(cx).unwrap().range, 0..5);
                input.commit_text("新", cx);
            }
            assert_eq!(workspace.read(cx).ai.input, "新");
            assert_eq!(
                pane.read(cx).ai_input.selection(),
                crate::text_input::Selection::collapsed("新".len())
            );
        })
        .unwrap();
    }

    /// Clicking places the caret on the nearest glyph boundary, dragging extends
    /// a selection, and a double click selects the whole prompt.
    #[gpui_kit::test]
    fn ai_prompt_pointer_places_the_caret_and_selects_text(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        workspace.update(cx, |workspace, cx| {
            workspace.ai.input = "abcd".to_owned();
            cx.notify();
        });
        let (handle, pane) = open_pane(cx, workspace.clone(), Pane::Ai);
        let focus = cx.update(|cx| workspace.read(cx).ai.focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            let text = window.find("ai-input-text").bounds();
            let mid_y = text.origin.y + text.size.height / 2.0;
            window.drag(
                // Quarter-glyph points stay clearly on the left of each boundary;
                // exact half-glyph points can round either way after px snapping.
                gpui_kit::point(text.origin.x + text.size.width / 16.0, mid_y),
                gpui_kit::point(text.origin.x + text.size.width * 9.0 / 16.0, mid_y),
                cx,
            );
            assert_eq!(
                pane.read(cx).ai_input.selection(),
                crate::text_input::Selection {
                    anchor: 0,
                    caret: 2
                }
            );

            window.double_click("ai-input-text", cx);
            assert_eq!(
                pane.read(cx).ai_input.selection(),
                crate::text_input::Selection {
                    anchor: 0,
                    caret: 4
                }
            );

            window.click_at(
                "ai-input-text",
                gpui_kit::point(text.size.width * 3.0 / 4.0, text.size.height / 2.0),
                cx,
            );
            assert_eq!(
                pane.read(cx).ai_input.selection(),
                crate::text_input::Selection::collapsed(3)
            );

            // Two logical rows: a click on the second row lands on its glyphs,
            // and a drag from the first row into the second selects across the
            // newline. Coordinates come from the painted text extents.
            workspace.update(cx, |workspace, cx| {
                workspace.ai.input = "abcd\nefgh".to_owned();
                cx.notify();
            });
            window.render_frame(cx);
            window.render_frame(cx);
            let text = window.find("ai-input-text").bounds();
            assert_eq!(
                text.size.height.as_f32(),
                2.0 * AI_INPUT_LINE_H,
                "two logical rows are painted for the two-line draft"
            );
            let advance = text.size.width.as_f32() / 4.0;
            window.click_at(
                "ai-input-text",
                gpui_kit::point(px(advance * 2.25), px(AI_INPUT_LINE_H * 1.5)),
                cx,
            );
            assert_eq!(
                pane.read(cx).ai_input.selection(),
                crate::text_input::Selection::collapsed("abcd\nef".len()),
                "clicking between the second and third glyph of row 2 puts the caret after 'ef'"
            );

            window.drag(
                gpui_kit::point(
                    text.origin.x + px(advance * 0.75),
                    text.origin.y + px(AI_INPUT_LINE_H * 0.5),
                ),
                gpui_kit::point(
                    text.origin.x + px(advance * 1.75),
                    text.origin.y + px(AI_INPUT_LINE_H * 1.5),
                ),
                cx,
            );
            assert_eq!(
                pane.read(cx).ai_input.selection(),
                crate::text_input::Selection {
                    anchor: 1,
                    caret: "abcd\nef".len()
                },
                "dragging into the second row extends the selection across the newline"
            );

            window.double_click("ai-input-text", cx);
            assert_eq!(
                pane.read(cx).ai_input.selection(),
                crate::text_input::Selection {
                    anchor: 0,
                    caret: "abcd\nefgh".len()
                },
                "double click selects the whole multiline draft"
            );
        })
        .unwrap();
    }

    /// The AI sidebar prompt used to paint a fixed caret bar even when it did
    /// not own the keyboard. Like the settings fields, only the focused, idle
    /// prompt in an active window shows the caret, and it blinks every 500 ms.
    #[gpui_kit::test]
    fn ai_prompt_caret_shows_only_while_focused_and_blinks(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        let (handle, pane) = open_pane(cx, workspace.clone(), Pane::Ai);
        let handle = handle.into();
        // Headless windows start inactive, and an inactive window paints no caret.
        cx.update_window(handle, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.is_window_active());
            assert_eq!(
                ai_caret_count(window),
                0,
                "the unfocused prompt paints no caret"
            );

            window.click("ai-input", cx);
            window.render_frame(cx);
            assert!(workspace.read(cx).ai.focus.is_focused(window));
            assert_ai_caret_in(window, "ai-input");
        })
        .unwrap();

        // One half-period later the focused caret hides; the next shows it again.
        advance_pane_clock(cx, crate::caret::CARET_BLINK_INTERVAL);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(ai_caret_count(window), 0, "the focused caret blinks off");
        })
        .unwrap();
        advance_pane_clock(cx, crate::caret::CARET_BLINK_INTERVAL);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_ai_caret_in(window, "ai-input");
        })
        .unwrap();

        // Typing makes the caret visible again at once and restarts the cycle.
        advance_pane_clock(cx, crate::caret::CARET_BLINK_INTERVAL);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(ai_caret_count(window), 0);
            window.input("hi", cx);
            window.render_frame(cx);
            assert_eq!(workspace.read(cx).ai.input, "hi");
            assert_ai_caret_in(window, "ai-input");

            // Moving keyboard focus elsewhere hides the caret; the focus observer
            // repaints the pane on the frame after the focus change settles.
            pane.update(cx, |pane, cx| pane.focus_content(window, cx));
            window.render_frame(cx);
            window.render_frame(cx);
            assert!(!workspace.read(cx).ai.focus.is_focused(window));
            assert_eq!(
                ai_caret_count(window),
                0,
                "an unfocused prompt paints no caret"
            );

            // Clicking the prompt again focuses it and shows the caret at once.
            window.click("ai-input", cx);
            window.render_frame(cx);
            assert!(workspace.read(cx).ai.focus.is_focused(window));
            assert_ai_caret_in(window, "ai-input");

            // A busy assistant hides the prompt caret; it returns when idle.
            workspace.update(cx, |workspace, cx| {
                workspace.ai.busy = true;
                cx.notify();
            });
            window.render_frame(cx);
            assert_eq!(ai_caret_count(window), 0, "a busy prompt hides the caret");
            workspace.update(cx, |workspace, cx| {
                workspace.ai.busy = false;
                cx.notify();
            });
            window.render_frame(cx);
            assert_ai_caret_in(window, "ai-input");
        })
        .unwrap();
    }

    /// The list search key comes from the shared binding table, not a literal
    /// Ctrl+F comparison in the pane handler.
    #[gpui_kit::test]
    fn custom_list_search_shortcut_replaces_ctrl_f(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        cx.update(|cx| {
            workspace.update(cx, |workspace, _| {
                workspace.names = Arc::new(vec![(0x1000, "main".to_owned())]);
            });
            let shared = workspace.read(cx).shortcuts.clone();
            crate::shortcuts::write(&shared)
                .set(
                    crate::shortcuts::ShortcutAction::ListSearch,
                    crate::shortcuts::KeyChord::parse("alt-s").expect("alt-s"),
                )
                .unwrap();
        });
        let (handle, pane) = open_pane(cx, workspace.clone(), Pane::Names);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            pane.update(cx, |pane, cx| pane.focus_content(window, cx));
            window.render_frame(cx);
            window.press("ctrl-f", cx);
            assert_eq!(
                window.find("list-filter-list-names").focused(),
                Some(false),
                "the old Ctrl+F must no longer activate search"
            );
            window.press("alt-s", cx);
            assert_eq!(
                window.find("list-filter-list-names").focused(),
                Some(true),
                "the configured search key activates the filter box"
            );
        })
        .unwrap();
    }

    /// Output rows are keyed by log line index and local-type rows by a struct
    /// size or field offset; neither is a code address. Double-clicking them
    /// must not navigate to that small integer (which made Kuna try to
    /// decompile address 0x13 and report it as unmapped).
    #[gpui_kit::test]
    fn output_and_struct_rows_do_not_navigate_to_row_keys(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/x64/corpus.exe");
        let bytes = std::fs::read(&fixture).expect("fixture binary");
        let project = std::env::temp_dir().join(format!(
            "recraft-pane-non-address-rows-{}.rcraft",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&project);
        recraft_core::Session::create(&project, &bytes, &mut |_, _| {}, &|| false)
            .expect("create project");
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        workspace.update(cx, |workspace, _| {
            for index in 0..20 {
                workspace.push_log(format!("输出行 {index}"), format!("output row {index}"));
            }
            workspace.structs = std::sync::Arc::new(vec![recraft_core::StructDef {
                name: "Probe".to_owned(),
                size: 0x10,
                fields: vec![recraft_core::StructField {
                    offset: 8,
                    name: "next".to_owned(),
                    kind: "ptr".to_owned(),
                }],
            }]);
        });
        let before = cx.update(|cx| workspace.read(cx).anchor_for_test());
        for (pane, row) in [(Pane::Output, 0x13usize), (Pane::Structs, 0)] {
            let (handle, _pane) = open_pane(cx, workspace.clone(), pane);
            cx.update_window(handle.into(), |_, window, cx| {
                window.render_frame(cx);
                window.double_click(("text-row", row), cx);
                window.render_frame(cx);
                assert_eq!(
                    workspace.read(cx).anchor_for_test(),
                    before,
                    "double-clicking {pane:?} row {row} must not navigate to its row key"
                );
            })
            .unwrap();
        }
        let target = 0x1_4000_1000u64;
        workspace.update(cx, |workspace, _| {
            workspace.hex = Arc::new(vec![(target, "48 89 5C 24 08".to_owned())]);
        });
        let (handle, _pane) = open_pane(cx, workspace.clone(), Pane::Hex);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.double_click(("text-row", 0usize), cx);
            window.render_frame(cx);
            assert_eq!(
                workspace.read(cx).anchor_for_test(),
                recraft_common::Address(target),
                "hex rows do carry real addresses and should still navigate"
            );
            assert_eq!(
                workspace.read(cx).focus_request,
                Some(Pane::View),
                "navigating from the hex pane should raise the listing tab"
            );
        })
        .unwrap();
        let _ = std::fs::remove_file(&project);
    }

    /// IDA's Imports table shows Address / Ordinal / Name / Library. Named
    /// imports leave Ordinal blank; ordinal-only imports move the number into
    /// the Ordinal column and leave Name blank.
    #[test]
    fn import_rows_show_idas_columns() {
        use crate::workspace::ImportRow;
        let named = ImportRow {
            address: 0x1_4001_8268,
            ordinal: Some(5),
            name: Some("CreateFileW".to_owned()),
            library: "KERNEL32.dll".to_owned(),
        };
        assert_eq!(
            import_cells(&named),
            (
                "0000000140018268".to_owned(),
                String::new(),
                "CreateFileW".to_owned(),
                "KERNEL32".to_owned(),
            )
        );
        assert!(import_row_matches(&named, "createfilew"));
        assert!(import_row_matches(&named, "kernel32.dll"));
        let ordinal_only = ImportRow {
            address: 0x1_4001_8000,
            ordinal: Some(10),
            name: None,
            library: "OLEAUT32.dll".to_owned(),
        };
        assert_eq!(
            import_cells(&ordinal_only),
            (
                "0000000140018000".to_owned(),
                "10".to_owned(),
                String::new(),
                "OLEAUT32".to_owned(),
            )
        );
        assert!(import_row_matches(&ordinal_only, "#10"));
        assert_eq!(import_library_label("KERNEL32.dll"), "KERNEL32");
        assert_eq!(
            import_library_label("api-ms-win-crt-runtime.dll"),
            "api-ms-win-crt-runtime"
        );
    }

    /// The Imports tab is IDA-like: one click selects the row (footer shows its
    /// line); a double click navigates to the IAT slot and raises the listing.
    #[gpui_kit::test]
    fn imports_pane_matches_ida_table_and_follows_on_double_click(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/real/crackme/crackme.exe");
        let bytes = std::fs::read(&fixture).expect("crackme fixture binary");
        let project = std::env::temp_dir().join(format!(
            "recraft-pane-imports-table-{}.rcraft",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&project);
        recraft_core::Session::create(&project, &bytes, &mut |_, _| {}, &|| false)
            .expect("create project");
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        let rows = cx.update(|cx| workspace.read(cx).import_rows.clone());
        assert!(
            rows.len() > 1,
            "the crackme fixture must expose imported functions"
        );
        assert_eq!(rows[0].address, 0x1_4001_8000);
        assert_eq!(
            rows[0].name.as_deref(),
            Some("QueryPerformanceCounter"),
            "the first IDA import row is QueryPerformanceCounter from KERNEL32"
        );
        assert_eq!(rows[0].library, "KERNEL32.dll");
        let target = rows[1].address;
        let before = cx.update(|cx| workspace.read(cx).anchor_for_test());
        workspace.update(cx, |workspace, _| {
            workspace.lang = crate::i18n::Lang::Zh;
            workspace
                .lang_cell
                .store(crate::i18n::Lang::Zh.code_u8(), Ordering::Relaxed);
            workspace.focus_request = None;
        });
        let (handle, _pane) = open_pane(cx, workspace.clone(), Pane::Imports);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            for (id, expected) in [
                ("imports-header-address", "地址"),
                ("imports-header-ordinal", "序号"),
                ("imports-header-name", "名称"),
                ("imports-header-library", "库"),
            ] {
                assert_eq!(
                    window.find(id).label(),
                    Some(expected),
                    "IDA-style Imports header {id}"
                );
            }
            assert_eq!(
                window.find(("import-address", 0usize)).label(),
                Some("0000000140018000")
            );
            assert_eq!(
                window.find(("import-name", 0usize)).label(),
                Some("QueryPerformanceCounter")
            );
            assert_eq!(
                window.find(("import-library", 0usize)).label(),
                Some("KERNEL32")
            );
            assert_eq!(
                window.find("imports-line-count").label(),
                Some(format!("行 1 / {}", rows.len()).as_str()),
                "the initial selection is the first import"
            );

            window.click(("import-row", 1usize), cx);
            window.render_frame(cx);
            assert_eq!(workspace.read(cx).imports_selected, Some(target));
            assert_eq!(
                workspace.read(cx).anchor_for_test(),
                before,
                "a single click only selects, as IDA does"
            );
            assert_eq!(
                workspace.read(cx).focus_request,
                None,
                "a single click must not leave the Imports tab"
            );
            assert_eq!(
                window.find("imports-line-count").label(),
                Some(format!("行 2 / {}", rows.len()).as_str()),
                "the footer reports the selected line"
            );

            window.double_click(("import-row", 1usize), cx);
            window.render_frame(cx);
            assert_eq!(
                workspace.read(cx).anchor_for_test(),
                recraft_common::Address(target),
                "double-clicking the import opens its IAT slot"
            );
            assert_eq!(
                workspace.read(cx).focus_request,
                Some(Pane::View),
                "double-clicking the import raises the listing tab"
            );
        })
        .unwrap();
        let _ = std::fs::remove_file(&project);
    }
}
