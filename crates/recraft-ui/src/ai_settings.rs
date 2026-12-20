// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! The AI provider settings window, opened from the AI pane's gear and the Options menu.
//!
//! This is the GPUI counterpart of the retired egui provider window: provider mode
//! (DeepSeek / OpenCode Go / Custom), endpoint + model, the sealed API key (display,
//! show/hide, copy, remember per provider, clear), max tokens and the agent system prompt.
//! The window owns a draft ([`ProviderSettings`] plus the text editors); nothing is
//! persisted until one of the Save buttons, and closing the window discards the draft.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::base::ElementExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Bounds, ClipboardItem, Context, Entity, EntityInputHandler, FocusHandle,
    MouseButton, Pixels, Render, Subscription, TestSupportExt, UTF16Selection, Window, div, rgb,
};
use recraft_ai::{PromptKind, PromptLanguage, ProviderMode, ProviderSettings};

use crate::caret::CaretBlink;
use crate::metrics::px;
use crate::text_input::{Piece, TextInput};
use crate::workspace::{AiStatus, Workspace};

const FONT_SIZE: f32 = 11.5;
const PROMPT_FONT_SIZE: f32 = 10.5;
/// One line of the prompt editor; the prompt is drawn as logical rows, one per `\n`.
const PROMPT_LINE_H: f32 = 16.0;
/// Height of the prompt editing box (14 lines).
const PROMPT_BOX_H: f32 = 224.0;

// Field indices in `AiSettingsPanel::inputs` (the prompt editor is `PROMPT_FIELD`).
const ENDPOINT_FIELD: usize = 0;
const MODEL_FIELD: usize = 1;
const KEY_ENV_FIELD: usize = 2;
const API_KEY_FIELD: usize = 3;
const TOKENS_FIELD: usize = 4;
const PROMPT_FIELD: usize = 5;

#[derive(Clone)]
struct Message {
    zh: String,
    en: String,
    error: bool,
}

/// The AI provider settings window, the root view of its own OS window.
pub struct AiSettingsPanel {
    workspace: Entity<Workspace>,
    /// Draft provider settings; `inputs` hold the editable text, `settings` the
    /// non-text state (remembered keys, prompt overrides, prompt language, …).
    settings: ProviderSettings,
    mode: ProviderMode,
    /// Text editors: endpoint, model, key variable, API key, max tokens.
    inputs: [TextInput; 5],
    prompt: TextInput,
    /// Focus handle per field; index 5 is the prompt editor.
    focus: [FocusHandle; 6],
    focus_field: usize,
    /// Blink phase of the focused field's caret. A click, key or edit turns it
    /// back on and restarts the cycle.
    caret: CaretBlink,
    /// Stops the caret while the window is inactive and resumes it when the window
    /// is active again.
    _caret_subscriptions: Vec<Subscription>,
    show_key: bool,
    model_menu_open: bool,
    prompts_open: bool,
    /// Whether the API key text was changed since the provider identity was last
    /// synced. An endpoint edit with an untouched key keeps that key on the old
    /// endpoint instead of silently sending it to the new one.
    key_touched: bool,
    message: Option<Message>,
    /// Where Save writes. Production uses `ProviderSettings::save()` (the per-user
    /// `ai-settings.json`); the tests give the panel its own temporary file.
    save_path: Option<std::path::PathBuf>,
}

impl AiSettingsPanel {
    pub fn new(workspace: Entity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = ProviderSettings::load();
        Self::with_settings(workspace, settings, None, window, cx)
    }

    fn with_settings(
        workspace: Entity<Workspace>,
        mut settings: ProviderSettings,
        save_path: Option<std::path::PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&workspace, |_, _, cx| cx.notify()).detach();
        // `load_from` restores the current key from `api_key_sealed`; when a file only
        // carries remembered per-provider keys, show the current provider's copy so an
        // emptied field genuinely means "no key".
        if settings.api_key.is_none()
            && let Some(key) = settings.remembered_key()
        {
            settings.api_key = Some(key);
        }
        let mode = ProviderMode::from_settings(&settings);
        let prompt_text = recraft_ai::system_prompt(&settings, PromptKind::Agent);
        let inputs = [
            TextInput::single_line(&settings.endpoint),
            TextInput::single_line(&settings.model),
            TextInput::single_line(&settings.api_key_env),
            TextInput::single_line(settings.api_key.as_deref().unwrap_or("")),
            TextInput::single_line(&settings.max_tokens.to_string()),
        ];
        // Each rendered editor is a tab stop, so gpui-base Root's Tab / Shift+Tab
        // traversal visits exactly the fields visible this frame; fields hidden
        // by the mode or a collapsed prompt editor are not painted and drop out.
        let focus = [
            cx.focus_handle().tab_stop(true),
            cx.focus_handle().tab_stop(true),
            cx.focus_handle().tab_stop(true),
            cx.focus_handle().tab_stop(true),
            cx.focus_handle().tab_stop(true),
            cx.focus_handle().tab_stop(true),
        ];
        let mut subscriptions: Vec<Subscription> = Vec::new();
        for (index, handle) in focus.iter().enumerate() {
            subscriptions.push(cx.on_focus(handle, window, move |panel, window, cx| {
                panel.focus_field = index;
                panel.wake_caret(window, cx);
            }));
            // Repaint without the caret as soon as focus leaves this field; the
            // blink loop then stops itself, or the newly focused field restarts it.
            subscriptions.push(cx.on_blur(handle, window, |_panel, _window, cx| {
                cx.notify();
            }));
        }
        subscriptions.push(cx.observe_window_activation(window, |panel, window, cx| {
            if !window.is_window_active() {
                panel.reset_caret(cx);
            } else if panel.focused_editable_field(window).is_some() {
                panel.wake_caret(window, cx);
            }
        }));
        Self {
            workspace,
            settings,
            mode,
            inputs,
            prompt: TextInput::multiline(&prompt_text),
            focus,
            focus_field: 0,
            caret: CaretBlink::new(),
            _caret_subscriptions: subscriptions,
            show_key: false,
            model_menu_open: false,
            prompts_open: false,
            key_touched: false,
            message: None,
            save_path,
        }
    }

    /// The window title, in the active UI language.
    pub fn title(lang: crate::i18n::Lang) -> &'static str {
        crate::i18n::pick(lang, "AI 设置", "AI settings")
    }

    fn input(&self, field: usize) -> &TextInput {
        if field == PROMPT_FIELD {
            &self.prompt
        } else {
            &self.inputs[field.min(TOKENS_FIELD)]
        }
    }

    fn input_mut(&mut self, field: usize) -> &mut TextInput {
        if field == PROMPT_FIELD {
            &mut self.prompt
        } else {
            &mut self.inputs[field.min(TOKENS_FIELD)]
        }
    }

    /// Fields that currently accept typed text (and therefore take part in Tab order
    /// and the IME handler).
    fn field_editable(&self, field: usize) -> bool {
        match field {
            ENDPOINT_FIELD | MODEL_FIELD | KEY_ENV_FIELD => self.mode == ProviderMode::Custom,
            API_KEY_FIELD | TOKENS_FIELD => true,
            PROMPT_FIELD => self.prompts_open,
            _ => false,
        }
    }

    /// The editable field that currently owns keyboard focus in `window`, if any.
    fn focused_editable_field(&self, window: &Window) -> Option<usize> {
        (0..=PROMPT_FIELD)
            .find(|field| self.field_editable(*field) && self.focus[*field].is_focused(window))
    }

    /// The field whose caret is painted this frame: only the focused editable field,
    /// and only while its window is active and the blink is in its visible phase.
    fn caret_field(&self, window: &Window) -> Option<usize> {
        if !self.caret.visible() || !window.is_window_active() {
            return None;
        }
        self.focused_editable_field(window)
    }

    fn set_message(&mut self, zh: impl Into<String>, en: impl Into<String>, error: bool) {
        self.message = Some(Message {
            zh: zh.into(),
            en: en.into(),
            error,
        });
    }

    fn sync_provider_fields(&mut self) {
        self.inputs[ENDPOINT_FIELD].sync(&self.settings.endpoint);
        self.inputs[MODEL_FIELD].sync(&self.settings.model);
        self.inputs[KEY_ENV_FIELD].sync(&self.settings.api_key_env);
        self.inputs[API_KEY_FIELD].sync(self.settings.api_key.as_deref().unwrap_or(""));
        self.inputs[TOKENS_FIELD].sync(&self.settings.max_tokens.to_string());
        self.key_touched = false;
        self.model_menu_open = false;
    }

    /// Keep only digits in the max-token field (five of them: the top of the valid range
    /// is 65536). Composing previews are left alone until they commit.
    fn sanitize_tokens(&mut self) {
        let current = self.inputs[TOKENS_FIELD].text().to_owned();
        let digits: String = current
            .chars()
            .filter(|ch| ch.is_ascii_digit())
            .take(5)
            .collect();
        if digits != current {
            self.inputs[TOKENS_FIELD].sync(&digits);
        }
    }

    /// Text currently shown as the endpoint: the editable field in Custom mode, the
    /// pinned preset endpoint otherwise.
    fn endpoint_text(&self) -> String {
        if self.mode == ProviderMode::Custom {
            self.inputs[ENDPOINT_FIELD].text().trim().to_owned()
        } else {
            self.settings.endpoint.clone()
        }
    }

    fn env_name_text(&self) -> String {
        if self.mode == ProviderMode::Custom {
            let typed = self.inputs[KEY_ENV_FIELD].text().trim();
            if typed.is_empty() {
                self.settings.api_key_env.clone()
            } else {
                typed.to_owned()
            }
        } else {
            self.settings.api_key_env.clone()
        }
    }

    /// The line under the key row: saved/detected/missing key plus whether the draft
    /// currently has everything a request needs.
    fn key_state_text(&self, lang: crate::i18n::Lang) -> String {
        let key = self.inputs[API_KEY_FIELD].text().trim();
        let env_name = self.env_name_text();
        let env_key = !env_name.is_empty()
            && std::env::var(&env_name)
                .ok()
                .is_some_and(|value| !value.is_empty());
        let key_state = if !key.is_empty() {
            crate::i18n::pick_owned(lang, "已输入密钥", "API key entered")
        } else if env_key {
            crate::i18n::pick_owned(
                lang,
                format!("检测到环境变量 {env_name}"),
                format!("Environment key detected ({env_name})"),
            )
        } else {
            crate::i18n::pick_owned(lang, "未设置密钥", "No API key set")
        };
        let ready = !self.endpoint_text().is_empty() && (!key.is_empty() || env_key);
        let state = if ready {
            crate::i18n::pick_owned(lang, "可用", "ready")
        } else {
            crate::i18n::pick_owned(lang, "未配置完整", "not fully configured")
        };
        format!("{key_state} · {state}")
    }

    fn prompt_is_overridden(&self) -> bool {
        self.settings
            .prompt_overrides
            .contains_key(&recraft_ai::prompt_key(
                PromptKind::Agent,
                self.settings.prompt_language,
            ))
    }

    // ------------------------------------------------------------------ actions

    fn pick_model(&mut self, model: &str, cx: &mut Context<Self>) {
        self.inputs[MODEL_FIELD].sync(model);
        self.settings.model = model.to_owned();
        self.model_menu_open = false;
        cx.notify();
    }

    fn toggle_prompt_language(&mut self, language: PromptLanguage, cx: &mut Context<Self>) {
        if self.settings.prompt_language == language {
            return;
        }
        self.settings.prompt_language = language;
        let text = recraft_ai::system_prompt(&self.settings, PromptKind::Agent);
        self.prompt.sync(&text);
        self.set_message(
            "提示词语言已切换，保存后生效；新对话中生效",
            "Prompt language switched; save to apply, and start a new chat",
            false,
        );
        cx.notify();
    }

    fn copy_key(&mut self, cx: &mut Context<Self>) {
        let key = self.inputs[API_KEY_FIELD].text().trim().to_owned();
        if key.is_empty() {
            self.set_message("没有可复制的密钥", "There is no API key to copy", true);
        } else {
            cx.write_to_clipboard(ClipboardItem::new_string(key));
            self.set_message("已复制密钥", "API key copied", false);
        }
        cx.notify();
    }

    /// Forget the stored key for the current provider (the draft's field and remembered
    /// copy). The Save button writes the removal to disk; closing the window keeps the key.
    fn clear_key(&mut self, cx: &mut Context<Self>) {
        self.settings.clear_api_key();
        self.inputs[API_KEY_FIELD].sync("");
        self.key_touched = true;
        self.set_message(
            "已清除当前提供方的已保存密钥（保存后生效）",
            "Cleared the saved key for this provider (save to apply)",
            false,
        );
        cx.notify();
    }

    /// Fold the Custom endpoint and the API-key field into `settings` as one unit:
    /// - an untouched key stays with the old endpoint (never travels to a new one);
    /// - an edited key applies to the endpoint now shown (empty clears it);
    /// - a new endpoint gets whatever key was remembered for its own identity.
    fn adopt_endpoint_and_key(&mut self) {
        let typed_key = self.inputs[API_KEY_FIELD].text().trim().to_owned();
        let new_endpoint = self.inputs[ENDPOINT_FIELD].text().trim().to_owned();
        if new_endpoint != self.settings.endpoint {
            let touched = self.key_touched;
            // Remember the old provider's key under the old identity, then give the new
            // identity only the key remembered for that endpoint.
            self.settings.set_endpoint(&new_endpoint);
            if touched {
                if typed_key.is_empty() {
                    self.settings.api_key = None;
                    self.settings
                        .saved_api_keys
                        .remove(&self.settings.provider_key_id());
                } else {
                    self.settings.api_key = Some(typed_key.clone());
                    self.settings.remember_current_key();
                }
            }
            self.key_touched = false;
        } else {
            self.apply_key_field();
        }
        self.inputs[ENDPOINT_FIELD].sync(&self.settings.endpoint);
        self.inputs[API_KEY_FIELD].sync(self.settings.api_key.as_deref().unwrap_or(""));
        self.key_touched = false;
        self.settings.refresh_enabled();
    }

    /// Apply the API-key text to the provider currently in `settings`.
    fn apply_key_field(&mut self) {
        let typed_key = self.inputs[API_KEY_FIELD].text().trim().to_owned();
        if typed_key.is_empty() {
            self.settings.clear_api_key();
        } else {
            self.inputs[API_KEY_FIELD].sync(&typed_key);
            self.settings.api_key = Some(typed_key);
            self.settings.remember_current_key();
        }
        self.inputs[API_KEY_FIELD].sync(self.settings.api_key.as_deref().unwrap_or(""));
        self.settings.refresh_enabled();
    }

    fn select_mode(&mut self, mode: ProviderMode, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == mode {
            return;
        }
        if self.mode == ProviderMode::Custom {
            self.adopt_endpoint_and_key();
        } else {
            self.apply_key_field();
        }
        self.settings.switch_mode(mode);
        self.mode = mode;
        self.sync_provider_fields();
        self.blur_hidden_focus(window, cx);
        self.set_message(
            format!("已切换到 {}（保存后生效）", mode.label()),
            format!("Switched to {} (save to apply)", mode.label()),
            false,
        );
        cx.notify();
    }

    /// A focused field that is about to vanish (the endpoint, model and key
    /// variable fields in a preset mode, or the collapsed prompt editor) must not
    /// keep the window's keyboard focus: that would leave Tab and typing bound to
    /// a handle that is no longer rendered. Clearing focus lets the next Tab (or
    /// the user's click) start over from the visible fields.
    fn blur_hidden_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let hidden = (0..=PROMPT_FIELD)
            .any(|field| self.focus[field].is_focused(window) && !self.field_editable(field));
        if hidden {
            window.blur(cx);
        }
    }

    /// Expand or collapse the system-prompt editor. Collapsing it while it owns
    /// the keyboard releases that focus instead of keeping it on a hidden editor.
    fn toggle_prompts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prompts_open = !self.prompts_open;
        self.blur_hidden_focus(window, cx);
        cx.notify();
    }

    /// Fold every editable field into the draft `settings`. Returns `Err(())` after
    /// showing a validation message when the max-token value is not usable.
    fn commit_fields(&mut self) -> Result<(), ()> {
        let tokens = self.inputs[TOKENS_FIELD].text().trim().to_owned();
        let Some(parsed) = tokens.parse::<usize>().ok() else {
            self.set_message(
                "最大 token 需为 1024–65536 的数字",
                "Max tokens must be a number between 1024 and 65536",
                true,
            );
            return Err(());
        };
        let clamped = parsed.clamp(1024, 65_536);
        self.settings.max_tokens = clamped;
        self.inputs[TOKENS_FIELD].sync(&clamped.to_string());

        if self.mode == ProviderMode::Custom {
            self.adopt_endpoint_and_key();
            let env = self.inputs[KEY_ENV_FIELD].text().trim().to_owned();
            if !env.is_empty() {
                self.inputs[KEY_ENV_FIELD].sync(&env);
                self.settings.api_key_env = env;
            }
        } else {
            self.apply_key_field();
        }

        let mut model = self.inputs[MODEL_FIELD].text().trim().to_owned();
        if model.is_empty()
            && let Some(preset) = self.mode.preset()
        {
            model = preset.default_model().to_owned();
        }
        self.inputs[MODEL_FIELD].sync(&model);
        self.settings.model = model;
        self.settings.refresh_enabled();
        self.commit_prompt_text();
        Ok(())
    }

    /// Store the prompt editor text as the override for the current prompt language,
    /// or clear the override when it matches (or empties out to) the shipped prompt.
    fn commit_prompt_text(&mut self) {
        let builtin = self.settings.builtin_prompt(PromptKind::Agent).to_owned();
        let text = self.prompt.text().to_owned();
        if text == builtin || text.trim().is_empty() {
            if self.prompt_is_overridden() {
                self.settings.set_prompt_override(PromptKind::Agent, None);
            }
        } else {
            self.settings
                .set_prompt_override(PromptKind::Agent, Some(text));
        }
        let actual = recraft_ai::system_prompt(&self.settings, PromptKind::Agent);
        // `sync` is a no-op for unchanged text, so saving leaves the caret and the undo
        // history alone. Clearing to an empty override snaps the editor back to built-in.
        self.prompt.sync(&actual);
    }

    fn persist(&mut self, ok_zh: &str, ok_en: &str, cx: &mut Context<Self>) {
        if self.commit_fields().is_err() {
            cx.notify();
            return;
        }
        let saved = match &self.save_path {
            Some(path) => self.settings.save_to(path),
            None => self.settings.save(),
        };
        match saved {
            Ok(()) => {
                self.set_message(
                    format!("{ok_zh} · {}", self.settings.describe()),
                    format!("{ok_en} · {}", self.settings.describe()),
                    false,
                );
                let enabled = self.settings.enabled;
                self.workspace.update(cx, |workspace, cx| {
                    workspace.push_log("AI 设置已保存", "AI settings saved");
                    // Keep the sidebar's provider snapshot in step with the saved file so
                    // the setup prompt appears / disappears without a restart.
                    workspace.ai.configured = enabled;
                    if !workspace.ai.busy {
                        workspace.ai.status = if enabled {
                            AiStatus::Ready
                        } else {
                            AiStatus::SavedIncomplete
                        };
                    }
                    cx.notify();
                });
            }
            Err(error) => {
                self.set_message(
                    format!("保存失败：{error}"),
                    format!("Save failed: {error}"),
                    true,
                );
            }
        }
        cx.notify();
    }

    fn save_settings(&mut self, cx: &mut Context<Self>) {
        self.persist("AI 设置已保存", "AI settings saved", cx);
    }

    fn save_prompt(&mut self, cx: &mut Context<Self>) {
        self.persist("提示词已保存", "Prompt saved", cx);
    }

    fn reset_prompt(&mut self, cx: &mut Context<Self>) {
        self.settings.set_prompt_override(PromptKind::Agent, None);
        let builtin = recraft_ai::system_prompt(&self.settings, PromptKind::Agent);
        self.prompt.sync(&builtin);
        self.persist("已恢复内置提示词", "Restored the built-in prompt", cx);
    }

    // -------------------------------------------------------------- input state

    /// Show the caret at once and restart its half-second blink cycle. Called when
    /// a field gains focus and whenever it receives a click, key or IME edit.
    fn wake_caret(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.caret.wake(window, cx, Self::tick_caret);
    }

    /// Stop the blink loop and leave the caret in its visible phase so the next
    /// focus starts with a lit caret.
    fn reset_caret(&mut self, cx: &mut Context<Self>) {
        self.caret.reset();
        cx.notify();
    }

    /// One caret timer tick: flip the phase while an editable field is focused in
    /// an active window; otherwise stop and leave the caret ready to be woken again.
    fn tick_caret(&mut self, epoch: u64, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let keep_blinking =
            window.is_window_active() && self.focused_editable_field(window).is_some();
        self.caret.tick(epoch, keep_blinking, cx)
    }

    fn field_pointer_down(
        &mut self,
        field: usize,
        column: usize,
        shift: bool,
        click_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_field = field;
        let text = self.input(field).text().to_owned();
        let index = byte_index_at_char(&text, column);
        let input = self.input_mut(field);
        if click_count >= 2 {
            input.end_drag();
            input.select_all();
        } else {
            input.place_caret(index, shift, true);
        }
        self.wake_caret(window, cx);
        cx.notify();
    }

    fn field_pointer_move(&mut self, field: usize, column: usize, cx: &mut Context<Self>) {
        if !self.field_editable(field) {
            return;
        }
        let text = self.input(field).text().to_owned();
        let index = byte_index_at_char(&text, column);
        if self.input_mut(field).drag_to(index) {
            cx.notify();
        }
    }

    fn field_pointer_up(&mut self, field: usize) {
        self.input_mut(field).end_drag();
    }

    #[allow(clippy::too_many_arguments)]
    fn prompt_pointer_down(
        &mut self,
        index: usize,
        shift: bool,
        click_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_field = PROMPT_FIELD;
        if click_count >= 2 {
            self.prompt.end_drag();
            self.prompt.select_all();
        } else {
            self.prompt.place_caret(index, shift, true);
        }
        self.wake_caret(window, cx);
        cx.notify();
    }

    fn prompt_pointer_move(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.prompts_open {
            return;
        }
        if self.prompt.drag_to(index) {
            cx.notify();
        }
    }

    fn prompt_pointer_up(&mut self) {
        self.prompt.end_drag();
    }

    /// Move focus to the next (or previous) editable text field in visual order.
    fn focus_next_field(
        &mut self,
        current: usize,
        backwards: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let order: Vec<usize> = (0..=PROMPT_FIELD)
            .filter(|field| self.field_editable(*field))
            .collect();
        if order.is_empty() {
            return;
        }
        let position = order
            .iter()
            .position(|field| *field == current)
            .unwrap_or(0);
        let count = order.len();
        let next = if backwards {
            order[(position + count - 1) % count]
        } else {
            order[(position + 1) % count]
        };
        self.focus_field = next;
        let handle = self.focus[next].clone();
        window.focus(&handle, cx);
        self.wake_caret(window, cx);
        cx.notify();
    }

    /// Keyboard editing for a text field: caret movement, selection, deletion,
    /// clipboard and undo. Printable text arrives through the IME/input handler; Enter
    /// inserts a line break in the prompt editor, and Tab moves to the next field.
    fn field_key_down(
        &mut self,
        field: usize,
        event: &gpui_kit::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.field_editable(field) {
            return false;
        }
        self.focus_field = field;
        self.wake_caret(window, cx);
        let keystroke = &event.keystroke;
        let command = keystroke.modifiers.control || keystroke.modifiers.platform;
        let shift = keystroke.modifiers.shift;
        let alt = keystroke.modifiers.alt;
        let multiline = self.input(field).is_multiline();
        if keystroke.key == "tab" && !command && !alt {
            self.focus_next_field(field, shift, window, cx);
            return true;
        }
        if multiline && keystroke.key == "enter" && !command && !alt {
            let changed = self.input_mut(field).insert("\n");
            if changed {
                cx.notify();
            }
            return true;
        }
        let before = self.input(field).text().to_owned();
        let handled = match keystroke.key.as_str() {
            "left" => {
                self.input_mut(field).move_left(shift, command);
                true
            }
            "right" => {
                self.input_mut(field).move_right(shift, command);
                true
            }
            "home" => {
                self.input_mut(field).move_home(shift);
                true
            }
            "end" => {
                self.input_mut(field).move_end(shift);
                true
            }
            "up" if multiline => {
                self.input_mut(field).move_vertical(true, shift);
                true
            }
            "down" if multiline => {
                self.input_mut(field).move_vertical(false, shift);
                true
            }
            "backspace" => {
                self.input_mut(field).backspace(command);
                true
            }
            "delete" => {
                self.input_mut(field).delete(command);
                true
            }
            "a" if command && !alt => {
                self.input_mut(field).select_all();
                true
            }
            "c" if command && !alt => {
                if let Some(text) = self.input(field).selected_text() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                true
            }
            "x" if command && !alt => {
                if let Some(text) = self.input_mut(field).cut() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                true
            }
            "v" if command && !alt => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.input_mut(field).insert(&text);
                }
                true
            }
            "z" if command && !alt => {
                if shift {
                    self.input_mut(field).redo();
                } else {
                    self.input_mut(field).undo();
                }
                true
            }
            "y" if command && !alt => {
                self.input_mut(field).redo();
                true
            }
            _ => false,
        };
        if handled {
            if field == TOKENS_FIELD {
                self.sanitize_tokens();
            }
            if field == API_KEY_FIELD && self.inputs[API_KEY_FIELD].text() != before {
                self.key_touched = true;
            }
            cx.notify();
        }
        handled
    }

    /// Apply one platform/IME replacement to the field that owns the keyboard.
    fn replace_field_text(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        composing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let field = self.focus_field;
        if !self.field_editable(field) {
            return;
        }
        let before = self.input(field).text().to_owned();
        let changed = self.input_mut(field).replace_range(range, text, composing);
        if changed {
            if field == TOKENS_FIELD {
                self.sanitize_tokens();
            }
            if field == API_KEY_FIELD && self.inputs[API_KEY_FIELD].text() != before {
                self.key_touched = true;
            }
            self.wake_caret(window, cx);
            cx.notify();
        }
    }
}

fn byte_index_at_char(text: &str, column: usize) -> usize {
    text.char_indices()
        .nth(column)
        .map(|(index, _)| index)
        .unwrap_or(text.len())
}

fn char_width(window: &mut Window, size: f32) -> f32 {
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
        .layout_line("0", px(size), std::slice::from_ref(&run), None)
        .width
        .as_f32();
    if width.is_finite() && width > 0.0 {
        width
    } else {
        px(size).as_f32() * 0.55
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PromptHitPiece {
    /// Byte offset of this piece in the committed prompt text.
    start: usize,
    text: String,
}

/// Where each painted visual row starts in the committed prompt text, and the
/// pieces it is made of. Built from the same wrapped rows that are painted, so
/// click translation uses the real glyph advances instead of a nominal column.
#[derive(Clone, Debug, Default)]
pub(crate) struct PromptHitLayout {
    rows: Vec<Vec<PromptHitPiece>>,
    end: usize,
}

impl PromptHitLayout {
    /// Index of the first visual row whose painted text reaches `byte` (a byte
    /// offset in the text the layout was built from). A caret at a soft-wrap
    /// boundary belongs to the row it ends, which is where its bar is painted.
    pub(crate) fn row_of(&self, byte: usize) -> usize {
        for (index, pieces) in self.rows.iter().enumerate() {
            let row_end = pieces.last().map(|piece| piece.start + piece.text.len());
            match row_end {
                Some(end) if byte > end => continue,
                _ => return index,
            }
        }
        self.rows.len().saturating_sub(1)
    }
}

fn prompt_font() -> gpui_kit::Font {
    gpui_kit::Font {
        family: "Consolas".into(),
        ..Default::default()
    }
}

fn prompt_text_run(len: usize) -> gpui_kit::TextRun {
    gpui_kit::TextRun {
        len,
        font: prompt_font(),
        color: gpui_kit::hsla(0.0, 0.0, 0.0, 1.0),
        background_color: None,
        underline: None,
        strikethrough: None,
    }
}

/// Shaped advance of one character under the prompt font. CJK text falls back
/// to a wide font, so assuming every character is one `0` width drifted the
/// caret away from the click.
fn prompt_char_width(
    window: &mut Window,
    ch: char,
    font_size: f32,
    cache: &mut HashMap<char, f32>,
) -> f32 {
    *cache.entry(ch).or_insert_with(|| {
        let mut buffer = [0u8; 4];
        let text = ch.encode_utf8(&mut buffer);
        let run = prompt_text_run(text.len());
        let width = window
            .text_system()
            .layout_line(text, px(font_size), std::slice::from_ref(&run), None)
            .width
            .as_f32();
        if width.is_finite() {
            width.max(0.0)
        } else {
            px(font_size).as_f32() * 0.55
        }
    })
}

/// The painted rows of the prompt editor, soft-wrapped by real glyph width.
pub(crate) fn prompt_rows(
    input: &TextInput,
    wrap_width: f32,
    font_size: f32,
    window: &mut Window,
) -> Vec<Vec<Piece>> {
    let mut cache: HashMap<char, f32> = HashMap::new();
    input.rows_wrapped_by(true, wrap_width, |ch| {
        prompt_char_width(window, ch, font_size, &mut cache)
    })
}

pub(crate) fn prompt_hit_layout(rows: &[Vec<Piece>], text: &str) -> PromptHitLayout {
    let mut hit_rows = Vec::with_capacity(rows.len());
    let mut rows = rows.iter();
    let mut line_base = 0usize;
    for line in text.split('\n') {
        let line_chars = line.chars().count();
        let empty_line = line_chars == 0;
        let mut consumed_chars = 0usize;
        for row in rows.by_ref() {
            let mut pieces = Vec::with_capacity(row.len());
            for piece in row {
                let start = line_base + byte_index_at_char(line, consumed_chars.min(line_chars));
                pieces.push(PromptHitPiece {
                    start,
                    text: piece.text.clone(),
                });
                consumed_chars += piece.text.chars().count();
            }
            hit_rows.push(pieces);
            // Each logical line uses at least one visual row; a non-empty line
            // consumes all its characters across as many rows as wrapping made.
            if empty_line || consumed_chars >= line_chars {
                break;
            }
        }
        line_base += line.len() + 1;
    }
    PromptHitLayout {
        rows: hit_rows,
        end: text.len(),
    }
}

/// Byte index in the prompt text under a click at `x` (window coordinates
/// relative to the text origin) on visual `row`. Rows past the end land at the
/// end of the text.
pub(crate) fn prompt_hit_index(
    layout: &PromptHitLayout,
    row: usize,
    x: f32,
    font_size: f32,
    window: &mut Window,
) -> usize {
    let Some(pieces) = layout.rows.get(row) else {
        return layout.end;
    };
    if pieces.is_empty() {
        return layout.end;
    }
    let x = x.max(0.0);
    let mut left = 0.0f32;
    for (index, piece) in pieces.iter().enumerate() {
        let last = index + 1 == pieces.len();
        if piece.text.is_empty() {
            if last {
                return piece.start.min(layout.end);
            }
            continue;
        }
        let run = prompt_text_run(piece.text.len());
        let line = window.text_system().layout_line(
            piece.text.as_str(),
            px(font_size),
            std::slice::from_ref(&run),
            None,
        );
        let width = line.width.as_f32();
        if x < left + width || last {
            let local = (x - left).max(0.0).min(width.max(0.0));
            let byte = prompt_closest_index(&line, piece.text.len(), local);
            return (piece.start + byte).min(layout.end);
        }
        left += width;
    }
    layout.end
}

/// Byte offset of the caret boundary nearest to `x` within one shaped piece.
///
/// `LineLayout::closest_index_for_x` only compares glyph *start* positions, so
/// past the last glyph's left edge it always jumps to the end of the line: a
/// click in the left half of the final character would still place the caret
/// after it. Using every boundary (each glyph start plus the line's right edge)
/// keeps the last character clickable on both sides, like an ordinary editor.
fn prompt_closest_index(line: &gpui_kit::LineLayout, text_len: usize, x: f32) -> usize {
    let mut boundaries: Vec<(f32, usize)> = Vec::new();
    for run in &line.runs {
        for glyph in &run.glyphs {
            boundaries.push((glyph.position.x.as_f32(), glyph.index));
        }
    }
    // One boundary past the final glyph; its index is the whole piece.
    boundaries.push((line.width.as_f32(), text_len));
    if boundaries.is_empty() {
        return 0;
    }
    boundaries.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let mut best = boundaries[0];
    let mut best_distance = (x - best.0).abs();
    for &(position, index) in &boundaries[1..] {
        // Glyphs in one cluster can share a position; the end boundary already
        // names the full piece, so a duplicate start boundary is redundant.
        if (position - best.0).abs() < f32::EPSILON && index > best.1 {
            continue;
        }
        let distance = (x - position).abs();
        if distance + 1e-4 < best_distance {
            best = (position, index);
            best_distance = distance;
        }
    }
    best.1.min(text_len)
}

/// Mask every displayed character (the selection, caret and IME preview positions stay
/// exactly where the real text has them).
fn masked_rows(rows: Vec<Vec<Piece>>) -> Vec<Vec<Piece>> {
    rows.into_iter()
        .map(|row| {
            row.into_iter()
                .map(|piece| Piece {
                    text: "•".repeat(piece.text.chars().count()),
                    ..piece
                })
                .collect()
        })
        .collect()
}

/// One painted span: the text, an optional selection wash, and a caret bar at its
/// right edge.
pub(crate) fn piece_span(piece: &Piece) -> AnyElement {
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
                .id("text-caret")
                .test_support()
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

/// A styled text button for the settings window.
fn settings_button(
    id: &'static str,
    label: String,
    primary: bool,
    enabled: bool,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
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
        .cursor_pointer()
        .child(label)
        .on_click(move |_event, window, cx| {
            if enabled {
                on_click(window, cx);
            }
        })
        .into_any_element()
}

/// A single-line, caret/selection/IME-capable text field. `input` is the committed
/// editor state; `view` owns the pointer and keyboard handlers.
fn editable_field(
    id: &'static str,
    input: &TextInput,
    masked: bool,
    focus: &FocusHandle,
    field: usize,
    show_caret: bool,
    view: Entity<AiSettingsPanel>,
) -> AnyElement {
    let chars_len = input.text().chars().count();
    let mut pieces = {
        let rows = input.rows(true);
        let masked_rows = if masked { masked_rows(rows) } else { rows };
        masked_rows.into_iter().next().unwrap_or_default()
    };
    if !show_caret {
        for piece in &mut pieces {
            piece.caret = false;
        }
    }
    let text_left: Rc<Cell<Option<Pixels>>> = Rc::new(Cell::new(None));
    let sink = text_left.clone();
    let down_left = text_left.clone();
    let drag_left = text_left;
    let down_view = view.clone();
    let drag_view = view.clone();
    let up_view = view.clone();
    let key_view = view.clone();
    let overlay_view = view;
    let down_focus = focus.clone();
    let overlay_focus = focus.clone();
    div()
        .id(id)
        .test_support()
        .h(px(22.0))
        .w_full()
        .min_w_0()
        .px_2()
        .flex()
        .items_center()
        .rounded_sm()
        .bg(rgb(crate::theme::surface_2()))
        .border_1()
        .border_color(rgb(crate::theme::border_strong()))
        .text_color(rgb(crate::theme::text()))
        .font_family("Consolas")
        .text_size(px(FONT_SIZE))
        .cursor_text()
        .track_focus(&down_focus)
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            window.focus(&down_focus, cx);
            let width = char_width(window, FONT_SIZE).max(1.0);
            let left = down_left.get().unwrap_or(event.position.x);
            let offset = (event.position.x - left).as_f32().max(0.0);
            let column = ((offset / width).round() as usize).min(chars_len);
            let shift = event.modifiers.shift;
            let click_count = event.click_count;
            down_view.update(cx, |panel, cx| {
                panel.field_pointer_down(field, column, shift, click_count, window, cx);
            });
            cx.stop_propagation();
        })
        .on_mouse_move(move |event, window, cx| {
            if event.pressed_button != Some(MouseButton::Left) {
                return;
            }
            let width = char_width(window, FONT_SIZE).max(1.0);
            let left = drag_left.get().unwrap_or(event.position.x);
            let offset = (event.position.x - left).as_f32().max(0.0);
            let column = ((offset / width).round() as usize).min(chars_len);
            drag_view.update(cx, |panel, cx| panel.field_pointer_move(field, column, cx));
        })
        .on_mouse_up(MouseButton::Left, move |_event, _window, cx| {
            up_view.update(cx, |panel, _cx| panel.field_pointer_up(field));
        })
        .on_key_down(move |event, window, cx| {
            let handled = key_view.update(cx, |panel, cx| {
                panel.field_key_down(field, event, window, cx)
            });
            if handled {
                cx.stop_propagation();
            }
        })
        .child(
            div()
                .relative()
                .flex()
                .items_center()
                .whitespace_nowrap()
                .on_prepaint(move |bounds, _, _| sink.set(Some(bounds.origin.x)))
                .children(pieces.iter().map(piece_span)),
        )
        .child(crate::ime::input_overlay(vec![overlay_focus], overlay_view))
        .into_any_element()
}

/// The prompt editor: a fixed-height scrollable box of soft-wrapped lines. Clicking
/// puts the caret at the nearest character boundary of the clicked visual row,
/// measured from the glyphs that are actually painted.
fn prompt_field(
    input: &TextInput,
    focus: &FocusHandle,
    view: Entity<AiSettingsPanel>,
    wrap_width: f32,
    show_caret: bool,
    window: &mut Window,
) -> AnyElement {
    let mut rows = prompt_rows(input, wrap_width, PROMPT_FONT_SIZE, window);
    if !show_caret {
        for row in &mut rows {
            for piece in row {
                piece.caret = false;
            }
        }
    }
    // While an IME composition preview is shown the caret drops the preview on
    // click; translate clicks against the committed text's layout.
    let hit_layout = if input.marked().is_some_and(|marked| !marked.is_empty()) {
        let mut plain = input.clone();
        plain.unmark();
        let plain_rows = prompt_rows(&plain, wrap_width, PROMPT_FONT_SIZE, window);
        prompt_hit_layout(&plain_rows, plain.text())
    } else {
        prompt_hit_layout(&rows, input.text())
    };
    let hit_layout = Rc::new(hit_layout);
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
    let overlay_view = view;
    let down_focus = focus.clone();
    let overlay_focus = focus.clone();
    let line_h = px(PROMPT_LINE_H).as_f32().max(1.0);
    let scroll = div()
        .h(px(PROMPT_BOX_H))
        .w_full()
        .min_w_0()
        .p_2()
        .rounded_sm()
        .bg(rgb(crate::theme::surface_2()))
        .border_1()
        .border_color(rgb(crate::theme::border_strong()))
        .text_color(rgb(crate::theme::text()))
        .font_family("Consolas")
        .text_size(px(PROMPT_FONT_SIZE))
        .cursor_text()
        .track_focus(&down_focus)
        .overflow_y_scrollbar()
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            window.focus(&down_focus, cx);
            // `on_prepaint` already includes the scroll container's element offset,
            // so this origin is where row 0 is painted right now.
            let (left, top) = down_origin
                .get()
                .unwrap_or((event.position.x, event.position.y));
            let x = (event.position.x - left).as_f32();
            let y = (event.position.y - top).as_f32().max(0.0);
            let row = (y / line_h).floor() as usize;
            let index = prompt_hit_index(&down_layout, row, x, PROMPT_FONT_SIZE, window);
            let shift = event.modifiers.shift;
            let click_count = event.click_count;
            down_view.update(cx, |panel, cx| {
                panel.prompt_pointer_down(index, shift, click_count, window, cx);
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
            let index = prompt_hit_index(&drag_layout, row, x, PROMPT_FONT_SIZE, window);
            drag_view.update(cx, |panel, cx| panel.prompt_pointer_move(index, cx));
        })
        .on_mouse_up(MouseButton::Left, move |_event, _window, cx| {
            up_view.update(cx, |panel, _cx| panel.prompt_pointer_up());
        })
        .on_key_down(move |event, window, cx| {
            let handled = key_view.update(cx, |panel, cx| {
                panel.field_key_down(PROMPT_FIELD, event, window, cx)
            });
            if handled {
                cx.stop_propagation();
            }
        })
        .child(
            div()
                .relative()
                .flex()
                .flex_col()
                .on_prepaint(move |bounds, _, _| sink.set(Some((bounds.origin.x, bounds.origin.y))))
                .children(rows.iter().map(|row| {
                    div()
                        .h(px(PROMPT_LINE_H))
                        .flex()
                        .items_center()
                        .whitespace_nowrap()
                        .children(row.iter().map(piece_span))
                })),
        )
        .child(crate::ime::input_overlay(vec![overlay_focus], overlay_view));

    // The id / test hook live on a plain wrapper: the scrollable wrapper owns the
    // pointer and keyboard handlers, and the observation hook must sit outside it.
    div()
        .id("ai-prompt-text")
        .test_support()
        .h(px(PROMPT_BOX_H))
        .w_full()
        .min_w_0()
        .cursor_text()
        .child(scroll)
        .into_any_element()
}

impl EntityInputHandler for AiSettingsPanel {
    fn text_for_range(
        &mut self,
        range: std::ops::Range<usize>,
        adjusted_range: &mut Option<std::ops::Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let field = self.focus_field;
        if !self.field_editable(field) {
            return None;
        }
        crate::ime::text_for_range(&self.input(field).view_text(), range, adjusted_range)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let field = self.focus_field;
        if !self.field_editable(field) {
            return None;
        }
        let input = self.input(field);
        if let Some(marked) = input.marked().filter(|marked| !marked.is_empty()) {
            let end = input.selection().caret + marked.encode_utf16().count();
            return Some(UTF16Selection {
                range: end..end,
                reversed: false,
            });
        }
        let selection = input.selection();
        Some(UTF16Selection {
            range: selection.anchor.min(selection.caret)..selection.anchor.max(selection.caret),
            reversed: selection.anchor > selection.caret,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        let field = self.focus_field;
        if !self.field_editable(field) {
            return None;
        }
        let input = self.input(field);
        let marked = input.marked().filter(|marked| !marked.is_empty())?;
        let start = input.selection().caret;
        Some(start..start + marked.encode_utf16().count())
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let field = self.focus_field;
        if self.field_editable(field) && self.input_mut(field).unmark() {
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
        self.replace_field_text(range, text, false, window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<std::ops::Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace_field_text(range, new_text, true, window, cx);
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
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let field = self.focus_field;
        if !self.field_editable(field) {
            return None;
        }
        let input = self.input(field);
        let view = input.view_text();
        let caret = input.caret_in_view().min(view.len());
        Some(view[..caret].encode_utf16().count())
    }

    fn accepts_text_input(&self, _window: &mut Window, _cx: &mut Context<Self>) -> bool {
        self.field_editable(self.focus_field)
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let field = self.focus_field;
        if !self.field_editable(field) {
            return None;
        }
        Some(self.input(field).view_text().encode_utf16().count())
    }
}

impl Render for AiSettingsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = self.workspace.read(cx).lang;
        // Only the focused editable field paints a caret, and only while its
        // window is active and the blink is in the visible phase.
        let caret_field = self.caret_field(window);
        // A collapsed prompt editor (or a field that just disappeared) must not keep a
        // composition preview alive.
        if (self.focus_field != PROMPT_FIELD || !self.field_editable(PROMPT_FIELD))
            && self.prompt.marked().is_some()
        {
            self.prompt.unmark();
        }
        let view = cx.entity();
        let pick = |zh: &'static str, en: &'static str| crate::i18n::pick(lang, zh, en);
        let hint = |text: String| -> AnyElement {
            div()
                .text_size(px(10.5))
                .text_color(rgb(crate::theme::muted()))
                .child(text)
                .into_any_element()
        };
        let label = |text: String| -> AnyElement {
            div()
                .w(px(108.0))
                .h(px(22.0))
                .flex_none()
                .flex()
                .items_center()
                .text_color(rgb(crate::theme::muted()))
                .child(text)
                .into_any_element()
        };
        let row = |label: AnyElement, control: AnyElement| -> AnyElement {
            div()
                .flex()
                .items_start()
                .gap_2()
                .child(label)
                .child(div().flex_1().min_w_0().child(control).into_any_element())
                .into_any_element()
        };

        // --- provider mode ------------------------------------------------------
        let mut mode_controls = div().flex().items_center().gap_1().flex_wrap();
        for mode in ProviderMode::ALL {
            let selected = self.mode == mode;
            let id = match mode {
                ProviderMode::DeepSeek => "ai-mode-deepseek",
                ProviderMode::OpenCodeGo => "ai-mode-opencode-go",
                ProviderMode::Custom => "ai-mode-custom",
            };
            let label_text = match mode {
                ProviderMode::Custom => {
                    crate::i18n::pick_owned(lang, "自定义 OpenAI 兼容", "Custom OpenAI-compatible")
                }
                other => other.label().to_owned(),
            };
            let click_view = view.clone();
            mode_controls = mode_controls.child(
                div()
                    .id(id)
                    .test_support()
                    .px_2()
                    .h(px(22.0))
                    .flex()
                    .items_center()
                    .rounded_sm()
                    .border_1()
                    .border_color(rgb(if selected {
                        crate::theme::accent()
                    } else {
                        crate::theme::border()
                    }))
                    .bg(rgb(if selected {
                        crate::theme::surface_2()
                    } else {
                        crate::theme::surface_1()
                    }))
                    .text_color(rgb(if selected {
                        crate::theme::accent()
                    } else {
                        crate::theme::text()
                    }))
                    .cursor_pointer()
                    .child(label_text)
                    .on_click(move |_event, window, cx| {
                        click_view.update(cx, |panel, cx| panel.select_mode(mode, window, cx));
                    }),
            );
        }
        let mode_row = row(
            label(pick("模式", "Mode").to_owned()),
            mode_controls.into_any_element(),
        );

        // --- endpoint / model / key variable -----------------------------------
        let endpoint_control: AnyElement = if self.mode == ProviderMode::Custom {
            editable_field(
                "ai-endpoint",
                &self.inputs[ENDPOINT_FIELD],
                false,
                &self.focus[ENDPOINT_FIELD],
                ENDPOINT_FIELD,
                caret_field == Some(ENDPOINT_FIELD),
                view.clone(),
            )
        } else {
            div()
                .h(px(22.0))
                .w_full()
                .px_2()
                .flex()
                .items_center()
                .rounded_sm()
                .bg(rgb(crate::theme::surface_2()))
                .border_1()
                .border_color(rgb(crate::theme::border()))
                .text_color(rgb(crate::theme::muted()))
                .font_family("Consolas")
                .text_size(px(FONT_SIZE))
                .child(
                    div()
                        .id("ai-endpoint-readonly")
                        .test_support()
                        .child(self.settings.endpoint.clone()),
                )
                .into_any_element()
        };
        let endpoint_row = row(label(pick("端点", "Endpoint").to_owned()), endpoint_control);

        let model_control: AnyElement = if self.mode == ProviderMode::Custom {
            editable_field(
                "ai-model",
                &self.inputs[MODEL_FIELD],
                false,
                &self.focus[MODEL_FIELD],
                MODEL_FIELD,
                caret_field == Some(MODEL_FIELD),
                view.clone(),
            )
        } else {
            let current_model = self.inputs[MODEL_FIELD].text().to_owned();
            let toggle_view = view.clone();
            let mut column = div().flex().flex_col().gap_1().items_start().child(
                div()
                    .id("ai-model-select")
                    .test_support()
                    .h(px(22.0))
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded_sm()
                    .bg(rgb(crate::theme::surface_2()))
                    .border_1()
                    .border_color(rgb(crate::theme::border_strong()))
                    .font_family("Consolas")
                    .text_size(px(FONT_SIZE))
                    .cursor_pointer()
                    .child(current_model)
                    .child("▾")
                    .on_click(move |_event, _window, cx| {
                        toggle_view.update(cx, |panel, cx| {
                            panel.model_menu_open = !panel.model_menu_open;
                            cx.notify();
                        });
                    }),
            );
            if self.model_menu_open
                && let Some(preset) = self.mode.preset()
            {
                let mut menu = div()
                    .id("ai-model-menu")
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_1()
                    .min_w(px(180.0))
                    .rounded_sm()
                    .bg(rgb(crate::theme::surface_2()))
                    .border_1()
                    .border_color(rgb(crate::theme::border()));
                for (index, model) in preset.models().iter().enumerate() {
                    let selected = self.inputs[MODEL_FIELD].text() == *model;
                    let option_view = view.clone();
                    let option_model = (*model).to_owned();
                    menu = menu.child(
                        div()
                            .id(("ai-model-option", index))
                            .test_support()
                            .h(px(20.0))
                            .px_2()
                            .flex()
                            .items_center()
                            .rounded_sm()
                            .bg(rgb(if selected {
                                crate::theme::surface_1()
                            } else {
                                crate::theme::surface_2()
                            }))
                            .text_color(rgb(if selected {
                                crate::theme::accent()
                            } else {
                                crate::theme::text()
                            }))
                            .font_family("Consolas")
                            .cursor_pointer()
                            .child(option_model.clone())
                            .on_click(move |_event, _window, cx| {
                                let model = option_model.clone();
                                option_view.update(cx, |panel, cx| panel.pick_model(&model, cx));
                            }),
                    );
                }
                column = column.child(menu);
            }
            column.into_any_element()
        };
        let model_row = row(label(pick("模型", "Model").to_owned()), model_control);

        let key_env_row: Option<AnyElement> = (self.mode == ProviderMode::Custom).then(|| {
            row(
                label(pick("密钥变量", "Key variable").to_owned()),
                editable_field(
                    "ai-key-env",
                    &self.inputs[KEY_ENV_FIELD],
                    false,
                    &self.focus[KEY_ENV_FIELD],
                    KEY_ENV_FIELD,
                    caret_field == Some(KEY_ENV_FIELD),
                    view.clone(),
                ),
            )
        });

        // --- API key ------------------------------------------------------------
        let key_row = {
            let toggle_view = view.clone();
            let copy_view = view.clone();
            let clear_view = view.clone();
            let control = div()
                .flex()
                .items_center()
                .gap_1()
                .child(div().flex_1().min_w_0().child(editable_field(
                    "ai-api-key",
                    &self.inputs[API_KEY_FIELD],
                    !self.show_key,
                    &self.focus[API_KEY_FIELD],
                    API_KEY_FIELD,
                    caret_field == Some(API_KEY_FIELD),
                    view.clone(),
                )))
                .child(settings_button(
                    "ai-key-toggle",
                    pick(
                        if self.show_key { "隐藏" } else { "显示" },
                        if self.show_key { "Hide" } else { "Show" },
                    )
                    .to_owned(),
                    false,
                    true,
                    move |_window, cx| {
                        toggle_view.update(cx, |panel, cx| {
                            panel.show_key = !panel.show_key;
                            cx.notify();
                        });
                    },
                ))
                .child(settings_button(
                    "ai-key-copy",
                    pick("复制", "Copy").to_owned(),
                    false,
                    true,
                    move |_window, cx| {
                        copy_view.update(cx, |panel, cx| panel.copy_key(cx));
                    },
                ))
                .child(settings_button(
                    "ai-clear-key",
                    pick("清除密钥", "Clear key").to_owned(),
                    false,
                    true,
                    move |_window, cx| {
                        clear_view.update(cx, |panel, cx| panel.clear_key(cx));
                    },
                ));
            row(
                label(pick("API 密钥", "API key").to_owned()),
                control.into_any_element(),
            )
        };

        let tokens_row = row(
            label(pick("最大 token", "Max tokens").to_owned()),
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().w(px(88.0)).child(editable_field(
                    "ai-tokens",
                    &self.inputs[TOKENS_FIELD],
                    false,
                    &self.focus[TOKENS_FIELD],
                    TOKENS_FIELD,
                    caret_field == Some(TOKENS_FIELD),
                    view.clone(),
                )))
                .child(hint(
                    pick(
                        "1024–65536；推理模型通常需要 32768 以上",
                        "1024–65536; reasoning models usually need 32768 or more",
                    )
                    .to_owned(),
                ))
                .into_any_element(),
        );

        // --- system prompt ------------------------------------------------------
        let toggle_prompts_view = view.clone();
        let prompts_toggle = div()
            .id("ai-prompts-toggle")
            .test_support()
            .h(px(24.0))
            .flex()
            .items_center()
            .gap_1()
            .cursor_pointer()
            .font_weight(gpui_kit::FontWeight::BOLD)
            .child(if self.prompts_open { "▾" } else { "▸" })
            .child(pick("系统提示词", "System prompt"))
            .on_click(move |_event, window, cx| {
                toggle_prompts_view.update(cx, |panel, cx| panel.toggle_prompts(window, cx));
            });

        let mut language_buttons = div().flex().items_center().gap_1();
        for language in [PromptLanguage::En, PromptLanguage::Zh] {
            let selected = self.settings.prompt_language == language;
            let id = if language == PromptLanguage::En {
                "ai-prompt-lang-en"
            } else {
                "ai-prompt-lang-zh"
            };
            let click_view = view.clone();
            language_buttons = language_buttons.child(
                div()
                    .id(id)
                    .test_support()
                    .px_2()
                    .h(px(22.0))
                    .flex()
                    .items_center()
                    .rounded_sm()
                    .border_1()
                    .border_color(rgb(if selected {
                        crate::theme::accent()
                    } else {
                        crate::theme::border()
                    }))
                    .bg(rgb(if selected {
                        crate::theme::surface_2()
                    } else {
                        crate::theme::surface_1()
                    }))
                    .text_color(rgb(if selected {
                        crate::theme::accent()
                    } else {
                        crate::theme::text()
                    }))
                    .cursor_pointer()
                    .child(language.label().to_owned())
                    .on_click(move |_event, _window, cx| {
                        click_view
                            .update(cx, |panel, cx| panel.toggle_prompt_language(language, cx));
                    }),
            );
        }

        // --- footer / message ---------------------------------------------------
        let message_line: Option<AnyElement> = self.message.as_ref().map(|message| {
            div()
                .id("ai-settings-message")
                .test_support()
                .text_size(px(11.0))
                .text_color(rgb(if message.error {
                    crate::theme::danger()
                } else {
                    crate::theme::success()
                }))
                .child(crate::i18n::pick_owned(
                    lang,
                    message.zh.clone(),
                    message.en.clone(),
                ))
                .into_any_element()
        });
        let save_view = view.clone();
        let prompt_save_view = view.clone();
        let prompt_reset_view = view.clone();
        let prompt_state = if self.prompt_is_overridden() {
            crate::i18n::pick_owned(lang, "当前：自定义提示词", "Current: customised prompt")
        } else {
            crate::i18n::pick_owned(lang, "当前：内置提示词", "Current: built-in prompt")
        };
        // Soft-wrap the prompt editor to the window width. The scrollbar allowance
        // keeps the last character off the overlay scrollbar; wrapping measures
        // real glyph advances so CJK fallback glyphs move to the next row instead
        // of overflowing the painted box.
        let wrap_width =
            (window.viewport_size().width.as_f32() - px(84.0).as_f32()).max(px(120.0).as_f32());

        let mut body = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .child(mode_row)
            .child(endpoint_row)
            .child(model_row)
            .children(key_env_row)
            .child(key_row)
            .child(
                div()
                    .id("ai-key-state")
                    .test_support()
                    .text_size(px(10.5))
                    .text_color(rgb(crate::theme::muted()))
                    .child(self.key_state_text(lang)),
            )
            .child(hint(pick(
                "密钥按当前用户加密保存；也可用上方的环境变量提供密钥。",
                "The key is sealed for this user; or provide it through the environment variable above.",
            )
            .to_owned()))
            .child(tokens_row)
            .child(
                div()
                    .h(px(1.0))
                    .w_full()
                    .bg(rgb(crate::theme::border())),
            )
            .child(prompts_toggle);
        if self.prompts_open {
            body = body
                .child(row(
                    label(pick("提示词语言", "Prompt language").to_owned()),
                    language_buttons.into_any_element(),
                ))
                .child(hint(
                    pick(
                        "系统提示词独立于界面语言；修改后在新对话中生效。",
                        "Independent of the UI language; changes apply to a new chat.",
                    )
                    .to_owned(),
                ))
                .child(prompt_field(
                    &self.prompt,
                    &self.focus[PROMPT_FIELD],
                    view.clone(),
                    wrap_width,
                    caret_field == Some(PROMPT_FIELD),
                    window,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(settings_button(
                            "ai-prompt-save",
                            pick("保存提示词", "Save prompt").to_owned(),
                            false,
                            true,
                            move |_window, cx| {
                                prompt_save_view.update(cx, |panel, cx| panel.save_prompt(cx));
                            },
                        ))
                        .child(settings_button(
                            "ai-prompt-reset",
                            pick("恢复内置", "Restore built-in").to_owned(),
                            false,
                            true,
                            move |_window, cx| {
                                prompt_reset_view.update(cx, |panel, cx| panel.reset_prompt(cx));
                            },
                        ))
                        .child(hint(prompt_state)),
                );
        }

        let save_label = pick("保存", "Save").to_owned();
        let close_label = pick("关闭", "Close").to_owned();
        let footer = div()
            .flex()
            .flex_col()
            .gap_1()
            .pt_1()
            .children(message_line)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(settings_button(
                        "ai-save",
                        save_label,
                        true,
                        true,
                        move |_window, cx| {
                            save_view.update(cx, |panel, cx| panel.save_settings(cx));
                        },
                    ))
                    .child(settings_button(
                        "ai-close",
                        close_label,
                        false,
                        true,
                        move |window, _cx| {
                            window.remove_window();
                        },
                    ))
                    .child(hint(
                        pick(
                            "保存后生效；关闭窗口不写入未保存的修改。",
                            "Save to apply; closing discards unsaved changes.",
                        )
                        .to_owned(),
                    )),
            );

        div()
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(rgb(crate::theme::surface_1()))
            .text_color(rgb(crate::theme::text()))
            .text_size(px(12.0))
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scrollbar()
                    .child(body),
            )
            .child(footer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caret::CARET_BLINK_INTERVAL;
    use gpui_kit::TestAppContext;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{Bounds, WindowBounds, WindowOptions, open_window, px, size};
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::time::Duration;

    const ABSENT_ENV: &str = "RECRAFT_AI_TEST_ABSENT_KEY_ENV";

    fn temp_path(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("recraft-ai-settings-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir.join("ai-settings.json")
    }

    fn open_settings(
        cx: &mut TestAppContext,
        workspace: Entity<Workspace>,
        settings: ProviderSettings,
        path: PathBuf,
    ) -> (gpui_kit::AnyWindowHandle, Entity<AiSettingsPanel>) {
        cx.update(|cx| {
            open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Default::default(),
                        // Tall enough that every section (including the prompt editor)
                        // is inside the viewport when a test clicks it.
                        size: size(px(760.0), px(1120.0)),
                    })),
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    cx.new(|cx| {
                        AiSettingsPanel::with_settings(
                            workspace.clone(),
                            settings.clone(),
                            Some(path.clone()),
                            window,
                            cx,
                        )
                    })
                },
            )
            .expect("open the AI settings window")
        })
    }

    fn deepseek_settings() -> ProviderSettings {
        ProviderSettings {
            endpoint: recraft_ai::DEEPSEEK_ENDPOINT.to_owned(),
            model: "deepseek-flash".to_owned(),
            api_key_env: ABSENT_ENV.to_owned(),
            api_key: Some("old-secret".to_owned()),
            saved_api_keys: BTreeMap::from([("deepseek".to_owned(), "old-secret".to_owned())]),
            max_tokens: 65_536,
            prompt_language: PromptLanguage::En,
            ..ProviderSettings::default()
        }
    }

    fn custom_settings() -> ProviderSettings {
        ProviderSettings {
            endpoint: "https://a.example".to_owned(),
            model: "model-a".to_owned(),
            api_key_env: ABSENT_ENV.to_owned(),
            api_key: Some("a-secret".to_owned()),
            saved_api_keys: BTreeMap::from([(
                "custom:https://a.example".to_owned(),
                "a-secret".to_owned(),
            )]),
            max_tokens: 4096,
            ..ProviderSettings::default()
        }
    }

    /// Number of caret bars in the last completed frame.
    fn caret_count(window: &Window) -> usize {
        window.find_all("text-caret").len()
    }

    /// The only caret in the last completed frame must sit inside `field_id`.
    fn assert_single_caret_in(window: &Window, field_id: &'static str) {
        let carets = window.find_all("text-caret");
        assert_eq!(carets.len(), 1, "expected one caret, inside {field_id}");
        let caret = carets[0].bounds();
        let field = window.find(field_id).bounds();
        let inside_x = caret.origin.x >= field.origin.x
            && caret.origin.x + caret.size.width <= field.origin.x + field.size.width;
        let inside_y = caret.origin.y >= field.origin.y
            && caret.origin.y + caret.size.height <= field.origin.y + field.size.height;
        assert!(
            inside_x && inside_y,
            "caret {caret:?} must be painted inside {field_id} {field:?}"
        );
    }

    /// Let queued foreground work run, move the executor clock forward and let the
    /// timers that became due wake the view.
    fn advance(cx: &mut TestAppContext, duration: Duration) {
        cx.run_until_parked();
        cx.executor().advance_clock(duration);
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn the_settings_window_edits_the_provider_and_saves_the_key(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        let path = temp_path("provider");
        let (handle, panel) =
            open_settings(cx, workspace.clone(), deepseek_settings(), path.clone());
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            for id in [
                "ai-mode-deepseek",
                "ai-mode-opencode-go",
                "ai-mode-custom",
                "ai-endpoint-readonly",
                "ai-model-select",
                "ai-api-key",
                "ai-key-toggle",
                "ai-key-copy",
                "ai-clear-key",
                "ai-tokens",
                "ai-prompts-toggle",
                "ai-save",
                "ai-close",
            ] {
                assert!(window.try_find(id).is_some(), "missing {id}");
            }
            assert!(
                window.try_find("ai-endpoint").is_none(),
                "a preset pins the endpoint; there is no editable endpoint field"
            );
            assert_eq!(panel.read(cx).mode, ProviderMode::DeepSeek);
            assert_eq!(panel.read(cx).inputs[API_KEY_FIELD].text(), "old-secret");
            assert!(window.try_find("ai-key-state").is_some());

            // Show/hide only changes how the key is painted; Copy takes the real draft text.
            window.click("ai-key-toggle", cx);
            assert!(panel.read(cx).show_key);
            window.render_frame(cx);
            window.click("ai-key-copy", cx);
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("old-secret")
            );

            // Clear key forgets the remembered copy for this provider.
            window.render_frame(cx);
            window.click("ai-clear-key", cx);
            assert_eq!(panel.read(cx).inputs[API_KEY_FIELD].text(), "");
            assert_eq!(panel.read(cx).settings.remembered_key(), None);

            // Type a fresh key through the IME handler, then pick the long model.
            window.render_frame(cx);
            window.click("ai-api-key", cx);
            window.input("sk-new", cx);
            assert_eq!(panel.read(cx).inputs[API_KEY_FIELD].text(), "sk-new");
            window.render_frame(cx);
            window.click("ai-model-select", cx);
            assert!(panel.read(cx).model_menu_open);
            window.render_frame(cx);
            assert!(window.try_find(("ai-model-option", 0usize)).is_some());
            window.click(("ai-model-option", 1usize), cx);
            assert_eq!(panel.read(cx).inputs[MODEL_FIELD].text(), "deepseek-v4-pro");

            // Switching to OpenCode Go leaves DeepSeek's freshly typed key behind: the
            // new provider starts with no key, and switching back restores the old one.
            window.render_frame(cx);
            window.click("ai-mode-opencode-go", cx);
            assert_eq!(panel.read(cx).mode, ProviderMode::OpenCodeGo);
            assert_eq!(
                panel.read(cx).inputs[ENDPOINT_FIELD].text(),
                recraft_ai::OPENCODE_GO_ENDPOINT
            );
            // deepseek-v4-pro is also an OpenCode Go model, so the picker keeps it.
            assert_eq!(panel.read(cx).inputs[MODEL_FIELD].text(), "deepseek-v4-pro");
            assert_eq!(panel.read(cx).inputs[API_KEY_FIELD].text(), "");
            assert_eq!(panel.read(cx).settings.remembered_key(), None);
            window.render_frame(cx);
            window.click("ai-mode-deepseek", cx);
            assert_eq!(panel.read(cx).inputs[API_KEY_FIELD].text(), "sk-new");
            window.render_frame(cx);

            // The prompt language button flips the draft; the main Save persists it.
            window.click("ai-prompts-toggle", cx);
            window.render_frame(cx);
            window.click("ai-prompt-lang-zh", cx);
            assert_eq!(panel.read(cx).settings.prompt_language, PromptLanguage::Zh);
            window.render_frame(cx);
            window.click("ai-save", cx);
            window.render_frame(cx);
            assert!(window.try_find("ai-settings-message").is_some());
        })
        .unwrap();

        let loaded = ProviderSettings::load_from(&path).expect("saved file");
        assert_eq!(loaded.endpoint, recraft_ai::DEEPSEEK_ENDPOINT);
        assert_eq!(loaded.model, "deepseek-v4-pro");
        assert_eq!(loaded.api_key.as_deref(), Some("sk-new"));
        assert_eq!(
            loaded.saved_api_keys.get("deepseek").map(String::as_str),
            Some("sk-new")
        );
        assert!(
            !loaded.saved_api_keys.contains_key("opencode-go"),
            "DeepSeek's key must not be remembered under OpenCode Go"
        );
        assert_eq!(loaded.prompt_language, PromptLanguage::Zh);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[gpui_kit::test]
    fn custom_endpoint_edits_keep_each_key_with_its_own_endpoint(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        let path = temp_path("custom");
        let settings = ProviderSettings {
            endpoint: "https://a.example".to_owned(),
            model: "model-a".to_owned(),
            api_key_env: ABSENT_ENV.to_owned(),
            api_key: Some("a-secret".to_owned()),
            saved_api_keys: BTreeMap::from([
                ("custom:https://a.example".to_owned(), "a-secret".to_owned()),
                ("custom:https://b.example".to_owned(), "b-secret".to_owned()),
            ]),
            max_tokens: 4096,
            ..ProviderSettings::default()
        };
        let (handle, panel) = open_settings(cx, workspace.clone(), settings, path.clone());
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(panel.read(cx).mode, ProviderMode::Custom);
            for id in ["ai-endpoint", "ai-model", "ai-key-env"] {
                assert!(window.try_find(id).is_some(), "Custom should show {id}");
            }
            // Select the whole endpoint and type a new URL through the platform handler.
            window.click("ai-endpoint", cx);
            window.press("ctrl-a", cx);
            window.input("https://b.example", cx);
            assert_eq!(
                panel.read(cx).inputs[ENDPOINT_FIELD].text(),
                "https://b.example"
            );
            // Caret movement and insertion work inside the field (not append-only).
            window.press("home", cx);
            assert_eq!(panel.read(cx).inputs[ENDPOINT_FIELD].selection().caret, 0);
            window.press("end", cx);
            assert_eq!(
                panel.read(cx).inputs[ENDPOINT_FIELD].selection().caret,
                "https://b.example".len()
            );
            window.render_frame(cx);
            window.click("ai-save", cx);
            // An untouched key stays with a.example; b.example restores its own key.
            assert_eq!(panel.read(cx).inputs[API_KEY_FIELD].text(), "b-secret");
        })
        .unwrap();
        let loaded = ProviderSettings::load_from(&path).expect("saved file");
        assert_eq!(loaded.endpoint, "https://b.example");
        assert_eq!(loaded.api_key.as_deref(), Some("b-secret"));
        assert_eq!(
            loaded
                .saved_api_keys
                .get("custom:https://a.example")
                .map(String::as_str),
            Some("a-secret")
        );
        assert_eq!(
            loaded
                .saved_api_keys
                .get("custom:https://b.example")
                .map(String::as_str),
            Some("b-secret")
        );

        // Moving to c.example and typing a fresh key: that key belongs to c.example and
        // is not remembered under b.example.
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("ai-endpoint", cx);
            window.press("ctrl-a", cx);
            window.input("https://c.example", cx);
            window.render_frame(cx);
            window.click("ai-api-key", cx);
            window.press("ctrl-a", cx);
            window.input("c-secret", cx);
            window.render_frame(cx);
            window.click("ai-save", cx);
        })
        .unwrap();
        let loaded = ProviderSettings::load_from(&path).expect("saved file");
        assert_eq!(loaded.endpoint, "https://c.example");
        assert_eq!(loaded.api_key.as_deref(), Some("c-secret"));
        assert_eq!(
            loaded
                .saved_api_keys
                .get("custom:https://b.example")
                .map(String::as_str),
            Some("b-secret")
        );
        assert_eq!(
            loaded
                .saved_api_keys
                .get("custom:https://c.example")
                .map(String::as_str),
            Some("c-secret")
        );

        // Clear + Save forgets c.example's stored key, leaving the other providers alone.
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("ai-clear-key", cx);
            window.render_frame(cx);
            window.click("ai-save", cx);
        })
        .unwrap();
        let loaded = ProviderSettings::load_from(&path).expect("saved file");
        assert_eq!(loaded.api_key, None);
        assert_eq!(loaded.saved_api_keys.get("custom:https://c.example"), None);
        assert_eq!(
            loaded
                .saved_api_keys
                .get("custom:https://a.example")
                .map(String::as_str),
            Some("a-secret")
        );
        assert!(
            !loaded.enabled,
            "no key and no env var: the provider is incomplete"
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[gpui_kit::test]
    fn the_prompt_editor_saves_overrides_and_restores_the_builtin_prompt(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        let path = temp_path("prompt");
        let settings = ProviderSettings {
            endpoint: recraft_ai::DEEPSEEK_ENDPOINT.to_owned(),
            model: "deepseek-flash".to_owned(),
            api_key_env: ABSENT_ENV.to_owned(),
            ..ProviderSettings::default()
        };
        let (handle, panel) = open_settings(cx, workspace.clone(), settings, path.clone());
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find("ai-prompt-text").is_none(),
                "the prompt editor is collapsed initially"
            );
            assert_eq!(panel.read(cx).prompt.text(), recraft_ai::AGENT_SYSTEM);
            window.click("ai-prompts-toggle", cx);
            assert!(
                panel.read(cx).prompts_open,
                "the prompt section toggle opened it"
            );
            window.render_frame(cx);
            assert!(
                window.try_find("ai-prompt-text").is_some(),
                "prompt editor visible"
            );
            window.click("ai-prompt-lang-zh", cx);
            window.render_frame(cx);
            assert_eq!(panel.read(cx).settings.prompt_language, PromptLanguage::Zh);
            assert_eq!(panel.read(cx).prompt.text(), recraft_ai::AGENT_SYSTEM_ZH);

            // Select all, type a Chinese prompt, press Enter for a second line, type on.
            window.click("ai-prompt-text", cx);
            window.press("ctrl-a", cx);
            window.input("你是测试助手。", cx);
            window.press("enter", cx);
            window.input("规则二", cx);
            assert_eq!(panel.read(cx).prompt.text(), "你是测试助手。\n规则二");
            window.render_frame(cx);
            window.click("ai-prompt-save", cx);
        })
        .unwrap();
        let loaded = ProviderSettings::load_from(&path).expect("saved file");
        assert_eq!(loaded.prompt_language, PromptLanguage::Zh);
        assert_eq!(
            loaded.prompt_overrides.get("zh:agent").map(String::as_str),
            Some("你是测试助手。\n规则二")
        );
        assert_eq!(
            recraft_ai::system_prompt(&loaded, PromptKind::Agent),
            "你是测试助手。\n规则二"
        );

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("ai-prompt-reset", cx);
            window.render_frame(cx);
            assert_eq!(panel.read(cx).prompt.text(), recraft_ai::AGENT_SYSTEM_ZH);
            // Switching the prompt language reloads that language's prompt (built-in
            // now that the override was reset), and the main Save persists the choice.
            window.click("ai-prompt-lang-en", cx);
            assert_eq!(panel.read(cx).prompt.text(), recraft_ai::AGENT_SYSTEM);
            window.render_frame(cx);
            window.click("ai-save", cx);
        })
        .unwrap();
        let loaded = ProviderSettings::load_from(&path).expect("saved file");
        assert_eq!(loaded.prompt_language, PromptLanguage::En);
        assert!(
            loaded.prompt_overrides.is_empty(),
            "Restore built-in removes the override instead of storing the shipped text"
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// The reported bug: clicking in the prompt editor put the caret somewhere
    /// else. Mixed ASCII/CJK text has unequal glyph advances, so the hit test
    /// must use the shaped line rather than a nominal column width.
    #[gpui_kit::test]
    fn prompt_clicks_land_on_the_glyph_under_the_pointer(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        let path = temp_path("prompt-click");
        let settings = ProviderSettings {
            endpoint: recraft_ai::DEEPSEEK_ENDPOINT.to_owned(),
            model: "deepseek-flash".to_owned(),
            api_key_env: ABSENT_ENV.to_owned(),
            ..ProviderSettings::default()
        };
        let (handle, panel) = open_settings(cx, workspace.clone(), settings, path.clone());
        let text = "你是测试助手。ABC规则二";
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("ai-prompts-toggle", cx);
            panel.update(cx, |panel, _| panel.prompt.sync(text));
            window.render_frame(cx);
            let inner = crate::metrics::px(9.0);
            let row_h = crate::metrics::px(PROMPT_LINE_H);
            let run = prompt_text_run(text.len());
            let line = window.text_system().layout_line(
                text,
                crate::metrics::px(PROMPT_FONT_SIZE),
                std::slice::from_ref(&run),
                None,
            );
            for (char_ix, (start, ch)) in text.char_indices().enumerate() {
                let end = start + ch.len_utf8();
                let left = line.x_for_index(start).as_f32();
                let right = line.x_for_index(end).as_f32();
                assert!(right > left, "glyph {char_ix} has a painted advance");
                for (fraction, expected) in [(0.25, start), (0.75, end)] {
                    let x = left + (right - left) * fraction;
                    window.click_at(
                        "ai-prompt-text",
                        gpui_kit::point(
                            inner + gpui_kit::px(x),
                            inner + gpui_kit::px(row_h.as_f32() / 2.0),
                        ),
                        cx,
                    );
                    assert_eq!(
                        panel.read(cx).prompt.selection().caret,
                        expected,
                        "click at {fraction} of char {char_ix} ({ch:?}) must land at byte {expected}"
                    );
                }
            }
            // Clicking the empty area past the end of the text lands at the end.
            window.click_at(
                "ai-prompt-text",
                gpui_kit::point(
                    inner + gpui_kit::px(line.width.as_f32() + 60.0),
                    inner + gpui_kit::px(row_h.as_f32() * 8.0),
                ),
                cx,
            );
            assert_eq!(panel.read(cx).prompt.selection().caret, text.len());

            // After scrolling, the painted rows move with the scroll offset. Click
            // the middle of the first visible row and expect the row that scrolled
            // into that spot (80 px = five 16 px rows).
            let long: String = (0..30).map(|n| format!("行{n:02}\n")).collect();
            panel.update(cx, |panel, _| panel.prompt.sync(&long));
            window.render_frame(cx);
            window.scroll(
                "ai-prompt-text",
                gpui_kit::ScrollDelta::Pixels(gpui_kit::point(gpui_kit::px(0.0), gpui_kit::px(-80.0))),
                cx,
            );
            window.render_frame(cx);
            // Row 5 is "行05"; each row is 3 characters (行 + two digits) plus \n:
            // 行 is 3 bytes + 2 digits + 1 newline = 6 bytes per row.
            window.click_at(
                "ai-prompt-text",
                gpui_kit::point(inner + gpui_kit::px(1.0), inner + gpui_kit::px(row_h.as_f32() * 0.5)),
                cx,
            );
            assert_eq!(
                panel.read(cx).prompt.selection().caret,
                5 * 6,
                "the click must target row 5 after scrolling down 5 rows"
            );
        })
        .unwrap();
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[gpui_kit::test]
    fn the_first_mode_pick_keeps_the_key_typed_before_any_endpoint_exists(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        let path = temp_path("first-pick");
        let (handle, panel) = open_settings(
            cx,
            workspace.clone(),
            ProviderSettings::default(),
            path.clone(),
        );
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(panel.read(cx).mode, ProviderMode::Custom);
            assert_eq!(panel.read(cx).inputs[ENDPOINT_FIELD].text(), "");
            // No endpoint has received anything yet: a key typed here follows the
            // first provider the user picks.
            window.click("ai-api-key", cx);
            window.input("first-key", cx);
            window.render_frame(cx);
            window.click("ai-mode-deepseek", cx);
            assert_eq!(panel.read(cx).mode, ProviderMode::DeepSeek);
            assert_eq!(
                panel.read(cx).inputs[ENDPOINT_FIELD].text(),
                recraft_ai::DEEPSEEK_ENDPOINT
            );
            assert_eq!(panel.read(cx).inputs[MODEL_FIELD].text(), "deepseek-flash");
            assert_eq!(panel.read(cx).inputs[API_KEY_FIELD].text(), "first-key");
            assert_eq!(
                panel.read(cx).settings.remembered_key().as_deref(),
                Some("first-key")
            );
            assert!(
                !panel
                    .read(cx)
                    .settings
                    .saved_api_keys
                    .contains_key("unconfigured"),
                "the empty-endpoint placeholder must not keep a stale key"
            );
            window.render_frame(cx);
            window.click("ai-save", cx);
        })
        .unwrap();
        let loaded = ProviderSettings::load_from(&path).expect("saved file");
        assert_eq!(loaded.endpoint, recraft_ai::DEEPSEEK_ENDPOINT);
        assert_eq!(loaded.api_key.as_deref(), Some("first-key"));
        assert_eq!(
            loaded.saved_api_keys.get("deepseek").map(String::as_str),
            Some("first-key")
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Issue #1: the AI settings window painted a caret in every text box at
    /// once. Only the focused, editable field may show a caret, and that caret
    /// has to blink: a visible half-period followed by a hidden one.
    #[gpui_kit::test]
    fn only_the_focused_field_shows_a_blinking_caret(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        let path = temp_path("caret");
        let (handle, panel) = open_settings(cx, workspace.clone(), custom_settings(), path.clone());
        // Headless windows start inactive and an inactive window must not paint a
        // caret; activate this one the way the real settings window is.
        cx.update_window(handle, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.is_window_active());
            assert_eq!(
                caret_count(window),
                0,
                "no field has focus yet, so none may paint a caret"
            );

            // Clicking a field focuses only that field: the one caret belongs to it.
            window.click("ai-endpoint", cx);
            assert!(panel.read(cx).focus[ENDPOINT_FIELD].is_focused(window));
            assert_eq!(panel.read(cx).caret_field(window), Some(ENDPOINT_FIELD));
            assert_single_caret_in(window, "ai-endpoint");

            // The caret follows keyboard focus: clicking another field moves the
            // single caret there and leaves the first field without one.
            window.click("ai-model", cx);
            assert!(!panel.read(cx).focus[ENDPOINT_FIELD].is_focused(window));
            assert_eq!(panel.read(cx).caret_field(window), Some(MODEL_FIELD));
            assert_single_caret_in(window, "ai-model");
        })
        .unwrap();

        // One half-period later the focused caret is in its hidden phase, and the
        // next half-period brings it back.
        advance(cx, CARET_BLINK_INTERVAL);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                caret_count(window),
                0,
                "the focused caret must blink off after its visible half-period"
            );
        })
        .unwrap();
        advance(cx, CARET_BLINK_INTERVAL);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_single_caret_in(window, "ai-model");
        })
        .unwrap();

        // Typing restarts the blink: the caret is visible again on the next frame.
        advance(cx, CARET_BLINK_INTERVAL);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(caret_count(window), 0);
            window.input("x", cx);
            window.render_frame(cx);
            assert_eq!(
                panel.read(cx).inputs[MODEL_FIELD].text(),
                "model-ax",
                "the key reached the focused field"
            );
            assert_single_caret_in(window, "ai-model");
        })
        .unwrap();

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            // Moving keyboard focus to another field moves the caret with it.
            window.click("ai-key-env", cx);
            assert_eq!(panel.read(cx).caret_field(window), Some(KEY_ENV_FIELD));
            assert_single_caret_in(window, "ai-key-env");

            // Opening the prompt editor and clicking into it moves the caret into
            // that editor; collapsing it again leaves no focusable field for it.
            window.click("ai-prompts-toggle", cx);
            window.render_frame(cx);
            assert_single_caret_in(window, "ai-key-env");
            window.click("ai-prompt-text", cx);
            assert_eq!(panel.read(cx).caret_field(window), Some(PROMPT_FIELD));
            assert_single_caret_in(window, "ai-prompt-text");
            window.click("ai-prompts-toggle", cx);
            window.render_frame(cx);
            assert_eq!(panel.read(cx).caret_field(window), None);
            assert_eq!(caret_count(window), 0);

            window.click("ai-tokens", cx);
            assert_eq!(panel.read(cx).caret_field(window), Some(TOKENS_FIELD));
            assert_single_caret_in(window, "ai-tokens");
        })
        .unwrap();

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Tab and Shift+Tab move keyboard focus through the visible editable fields
    /// in visual order. gpui-base Root binds the keys and walks GPUI's tab stops,
    /// so fields hidden by the current mode or a collapsed prompt editor are
    /// skipped, and the newly focused field paints the blinking caret.
    #[gpui_kit::test]
    fn tab_moves_focus_through_the_visible_editable_fields(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        let path = temp_path("tab-order");
        let (handle, panel) = open_settings(cx, workspace.clone(), custom_settings(), path.clone());
        // The caret only paints in the active window; focus movement itself does
        // not depend on activation.
        cx.update_window(handle, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();

        let expect_focus = |window: &mut Window, cx: &mut App, field: usize, id: &'static str| {
            window.render_frame(cx);
            assert_eq!(panel.read(cx).focus_field, field, "focus_field tracks {id}");
            assert!(
                panel.read(cx).focus[field].is_focused(window),
                "{id} must own keyboard focus"
            );
            assert_eq!(panel.read(cx).caret_field(window), Some(field));
            assert_single_caret_in(window, id);
        };

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(caret_count(window), 0, "no field starts focused");

            // With nothing focused yet, GPUI's Root puts Tab on the first stop.
            window.press("tab", cx);
            expect_focus(window, cx, ENDPOINT_FIELD, "ai-endpoint");
            for (field, id) in [
                (MODEL_FIELD, "ai-model"),
                (KEY_ENV_FIELD, "ai-key-env"),
                (API_KEY_FIELD, "ai-api-key"),
                (TOKENS_FIELD, "ai-tokens"),
            ] {
                window.press("tab", cx);
                expect_focus(window, cx, field, id);
            }

            // Tab wraps from the last visible field to the first; Shift+Tab walks back.
            window.press("tab", cx);
            expect_focus(window, cx, ENDPOINT_FIELD, "ai-endpoint");
            window.press("shift-tab", cx);
            expect_focus(window, cx, TOKENS_FIELD, "ai-tokens");

            // Expanding the prompt editor appends it to the visual order.
            window.click("ai-prompts-toggle", cx);
            window.render_frame(cx);
            assert_eq!(panel.read(cx).caret_field(window), Some(TOKENS_FIELD));
            window.press("tab", cx);
            expect_focus(window, cx, PROMPT_FIELD, "ai-prompt-text");
            window.press("shift-tab", cx);
            expect_focus(window, cx, TOKENS_FIELD, "ai-tokens");
            window.press("tab", cx);
            expect_focus(window, cx, PROMPT_FIELD, "ai-prompt-text");

            // Collapsing the prompt editor drops it from the order: Tab from the
            // now hidden editor lands on the first remaining field.
            window.click("ai-prompts-toggle", cx);
            window.render_frame(cx);
            assert_eq!(panel.read(cx).caret_field(window), None);
            window.press("tab", cx);
            expect_focus(window, cx, ENDPOINT_FIELD, "ai-endpoint");

            // Preset modes only show the API key and max-token fields, so Tab
            // visits just those two and skips the hidden endpoint/model/env fields.
            window.click("ai-mode-deepseek", cx);
            window.render_frame(cx);
            window.press("tab", cx);
            expect_focus(window, cx, API_KEY_FIELD, "ai-api-key");
            window.press("tab", cx);
            expect_focus(window, cx, TOKENS_FIELD, "ai-tokens");
            window.press("tab", cx);
            expect_focus(window, cx, API_KEY_FIELD, "ai-api-key");
        })
        .unwrap();

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
