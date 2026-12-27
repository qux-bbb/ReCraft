// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Central keyboard-shortcut registry.
//!
//! Every command-level key in the gpui UI is described once here: its stable
//! id (used by `gpui-state.json`), its bilingual label, its default key and
//! the contexts in which it is live.  Views no longer compare raw keystrokes;
//! they ask this table for the action a key means, so a binding edited on the
//! shortcut page takes effect everywhere without restarting the app.
//!
//! Text-editing keys, dialog-local Enter/Esc handling and arrow navigation are
//! deliberately not in this table: they belong to the controls themselves.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use gpui_kit::Keystroke;
use serde::{Deserialize, Serialize};

use crate::i18n::{Lang, pick};

/// Contexts in which an action can fire. `GLOBAL` overlaps every other scope
/// because the shell listens above the dock; the view scopes are disjoint and
/// may therefore reuse a key (Enter follows in the listing and sends in AI).
pub mod scope {
    pub const GLOBAL: u8 = 1 << 0;
    pub const LISTING: u8 = 1 << 1;
    pub const PSEUDO: u8 = 1 << 2;
    pub const LISTS: u8 = 1 << 3;
    pub const AI: u8 = 1 << 4;
    pub const VIEWS: u8 = LISTING | PSEUDO;
}

fn scopes_overlap(a: u8, b: u8) -> bool {
    // Global actions listen at the shell, above every view, so they overlap
    // every other scope even though the bit masks are disjoint.
    a & b != 0 || a & scope::GLOBAL != 0 || b & scope::GLOBAL != 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(usize)]
pub enum ShortcutAction {
    // Pane navigation.
    PaneListing,
    PanePseudo,
    PaneHex,
    PaneFunctions,
    PaneStrings,
    PaneStructs,
    PaneImports,
    PaneExports,
    PaneNames,
    PaneSegments,
    PaneGraph,
    PaneXrefs,
    PaneAi,
    PaneOutput,
    // Global commands.
    ZoomIn,
    ZoomOut,
    ZoomReset,
    ToggleTheme,
    OpenShortcuts,
    // Shared by listing and pseudocode.
    ToggleDecompile,
    XrefsTo,
    XrefsFrom,
    Rename,
    Copy,
    // Listing.
    ListingGoto,
    ListingComment,
    ListingBack,
    ListingForward,
    ListingFollow,
    ListingPalette,
    ListingUndefine,
    ListingMarkString,
    ListingPrototype,
    ListingUndo,
    ListingRedo,
    // Pseudocode.
    PseudoComment,
    PseudoVar,
    PseudoCollapse,
    PseudoExpand,
    PseudoSelectAll,
    // List panes.
    ListSearch,
    // AI pane.
    AiSend,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortcutGroup {
    Panes,
    Global,
    Navigation,
    Listing,
    Pseudo,
    Lists,
    Ai,
}

impl ShortcutGroup {
    pub fn label(self, lang: Lang) -> &'static str {
        match self {
            ShortcutGroup::Panes => pick(lang, "窗口导航", "Pane navigation"),
            ShortcutGroup::Global => pick(lang, "全局", "Global"),
            ShortcutGroup::Navigation => pick(lang, "导航与引用", "Navigation and references"),
            ShortcutGroup::Listing => pick(lang, "反汇编", "Listing"),
            ShortcutGroup::Pseudo => pick(lang, "反编译", "Decompile"),
            ShortcutGroup::Lists => pick(lang, "列表", "Lists"),
            ShortcutGroup::Ai => pick(lang, "AI 助手", "AI assistant"),
        }
    }
}

/// One row of the shortcut registry.
pub struct ShortcutMeta {
    pub action: ShortcutAction,
    /// Stable key in `gpui-state.json`.
    pub id: &'static str,
    pub zh: &'static str,
    pub en: &'static str,
    /// GPUI syntax: modifiers in `ctrl-alt-shift-win-fn` order then the key.
    pub default: Option<&'static str>,
    pub group: ShortcutGroup,
    /// Bit mask of [`scope`] constants.
    pub scopes: u8,
}

/// The single source of truth for all configurable shortcuts.
pub static SHORTCUTS: &[ShortcutMeta] = &[
    ShortcutMeta {
        action: ShortcutAction::PaneListing,
        id: "pane.listing",
        zh: "反汇编窗口",
        en: "Listing window",
        default: None,
        group: ShortcutGroup::Panes,
        scopes: scope::GLOBAL,
    },
    ShortcutMeta {
        action: ShortcutAction::PanePseudo,
        id: "pane.pseudo",
        zh: "反编译窗口",
        en: "Decompile window",
        default: Some("f5"),
        group: ShortcutGroup::Panes,
        scopes: scope::GLOBAL,
    },
    ShortcutMeta {
        action: ShortcutAction::PaneHex,
        id: "pane.hex",
        zh: "十六进制窗口",
        en: "Hex window",
        default: Some("f9"),
        group: ShortcutGroup::Panes,
        scopes: scope::GLOBAL,
    },
    ShortcutMeta {
        action: ShortcutAction::PaneFunctions,
        id: "pane.functions",
        zh: "函数窗口",
        en: "Functions window",
        default: Some("f2"),
        group: ShortcutGroup::Panes,
        scopes: scope::GLOBAL,
    },
    ShortcutMeta {
        action: ShortcutAction::PaneStrings,
        id: "pane.strings",
        zh: "字符串窗口",
        en: "Strings window",
        default: Some("shift-f12"),
        group: ShortcutGroup::Panes,
        scopes: scope::GLOBAL,
    },
    ShortcutMeta {
        action: ShortcutAction::PaneStructs,
        id: "pane.structs",
        zh: "本地类型窗口",
        en: "Local types window",
        default: Some("f11"),
        group: ShortcutGroup::Panes,
        scopes: scope::GLOBAL,
    },
    ShortcutMeta {
        action: ShortcutAction::PaneImports,
        id: "pane.imports",
        zh: "导入窗口",
        en: "Imports window",
        default: Some("f6"),
        group: ShortcutGroup::Panes,
        scopes: scope::GLOBAL,
    },
    ShortcutMeta {
        action: ShortcutAction::PaneExports,
        id: "pane.exports",
        zh: "导出窗口",
        en: "Exports window",
        default: None,
        group: ShortcutGroup::Panes,
        scopes: scope::GLOBAL,
    },
    ShortcutMeta {
        action: ShortcutAction::PaneNames,
        id: "pane.names",
        zh: "名称窗口",
        en: "Names window",
        default: Some("f3"),
        group: ShortcutGroup::Panes,
        scopes: scope::GLOBAL,
    },
    ShortcutMeta {
        action: ShortcutAction::PaneSegments,
        id: "pane.segments",
        zh: "段窗口",
        en: "Segments window",
        default: Some("f8"),
        group: ShortcutGroup::Panes,
        scopes: scope::GLOBAL,
    },
    ShortcutMeta {
        action: ShortcutAction::PaneGraph,
        id: "pane.graph",
        zh: "图形概览窗口",
        en: "Graph overview window",
        default: None,
        group: ShortcutGroup::Panes,
        scopes: scope::GLOBAL,
    },
    ShortcutMeta {
        action: ShortcutAction::PaneXrefs,
        id: "pane.xrefs",
        zh: "交叉引用窗口",
        en: "Xrefs window",
        default: Some("f7"),
        group: ShortcutGroup::Panes,
        scopes: scope::GLOBAL,
    },
    ShortcutMeta {
        action: ShortcutAction::PaneAi,
        id: "pane.ai",
        zh: "AI 助手窗口",
        en: "AI window",
        default: Some("f10"),
        group: ShortcutGroup::Panes,
        scopes: scope::GLOBAL,
    },
    ShortcutMeta {
        action: ShortcutAction::PaneOutput,
        id: "pane.output",
        zh: "输出窗口",
        en: "Output window",
        default: None,
        group: ShortcutGroup::Panes,
        scopes: scope::GLOBAL,
    },
    ShortcutMeta {
        action: ShortcutAction::ZoomIn,
        id: "global.zoom_in",
        zh: "放大界面",
        en: "Zoom in",
        default: Some("ctrl-="),
        group: ShortcutGroup::Global,
        scopes: scope::GLOBAL,
    },
    ShortcutMeta {
        action: ShortcutAction::ZoomOut,
        id: "global.zoom_out",
        zh: "缩小界面",
        en: "Zoom out",
        default: Some("ctrl--"),
        group: ShortcutGroup::Global,
        scopes: scope::GLOBAL,
    },
    ShortcutMeta {
        action: ShortcutAction::ZoomReset,
        id: "global.zoom_reset",
        zh: "重置界面缩放",
        en: "Reset zoom",
        default: Some("ctrl-0"),
        group: ShortcutGroup::Global,
        scopes: scope::GLOBAL,
    },
    ShortcutMeta {
        action: ShortcutAction::ToggleTheme,
        id: "global.theme",
        zh: "切换浅色 / 深色主题",
        en: "Toggle light / dark theme",
        default: Some("ctrl-t"),
        group: ShortcutGroup::Global,
        scopes: scope::GLOBAL,
    },
    ShortcutMeta {
        action: ShortcutAction::OpenShortcuts,
        id: "global.shortcuts",
        zh: "打开快捷键设置",
        en: "Open keyboard shortcuts",
        default: Some("f1"),
        group: ShortcutGroup::Global,
        scopes: scope::GLOBAL,
    },
    ShortcutMeta {
        action: ShortcutAction::ToggleDecompile,
        id: "view.toggle",
        zh: "在反汇编与反编译之间切换",
        en: "Toggle listing / decompile",
        default: Some("tab"),
        group: ShortcutGroup::Navigation,
        scopes: scope::VIEWS,
    },
    ShortcutMeta {
        action: ShortcutAction::XrefsTo,
        id: "view.xrefs_to",
        zh: "交叉引用",
        en: "Xrefs to",
        default: Some("x"),
        group: ShortcutGroup::Navigation,
        scopes: scope::VIEWS,
    },
    ShortcutMeta {
        action: ShortcutAction::XrefsFrom,
        id: "view.xrefs_from",
        zh: "引用出去",
        en: "Xrefs from",
        default: Some("ctrl-j"),
        group: ShortcutGroup::Navigation,
        scopes: scope::VIEWS,
    },
    ShortcutMeta {
        action: ShortcutAction::Rename,
        id: "view.rename",
        zh: "重命名",
        en: "Rename",
        default: Some("n"),
        group: ShortcutGroup::Navigation,
        scopes: scope::VIEWS,
    },
    ShortcutMeta {
        action: ShortcutAction::Copy,
        id: "view.copy",
        zh: "复制选中项",
        en: "Copy selection",
        default: Some("ctrl-c"),
        group: ShortcutGroup::Navigation,
        scopes: scope::VIEWS,
    },
    ShortcutMeta {
        action: ShortcutAction::ListingGoto,
        id: "listing.goto",
        zh: "跳转到地址…",
        en: "Jump to address…",
        default: Some("g"),
        group: ShortcutGroup::Listing,
        scopes: scope::LISTING,
    },
    ShortcutMeta {
        action: ShortcutAction::ListingComment,
        id: "listing.comment",
        zh: "注释…",
        en: "Comment…",
        default: Some(";"),
        group: ShortcutGroup::Listing,
        scopes: scope::LISTING,
    },
    ShortcutMeta {
        action: ShortcutAction::ListingBack,
        id: "listing.back",
        zh: "后退",
        en: "Back",
        default: Some("escape"),
        group: ShortcutGroup::Listing,
        scopes: scope::LISTING,
    },
    ShortcutMeta {
        action: ShortcutAction::ListingForward,
        id: "listing.forward",
        zh: "前进",
        en: "Forward",
        default: None,
        group: ShortcutGroup::Listing,
        scopes: scope::LISTING,
    },
    ShortcutMeta {
        action: ShortcutAction::ListingFollow,
        id: "listing.follow",
        zh: "跟随操作数",
        en: "Follow operand",
        default: Some("enter"),
        group: ShortcutGroup::Listing,
        scopes: scope::LISTING,
    },
    ShortcutMeta {
        action: ShortcutAction::ListingPalette,
        id: "listing.palette",
        zh: "命令面板",
        en: "Command palette",
        default: Some("ctrl-p"),
        group: ShortcutGroup::Listing,
        scopes: scope::LISTING,
    },
    ShortcutMeta {
        action: ShortcutAction::ListingUndefine,
        id: "listing.undefine",
        zh: "取消定义",
        en: "Undefine",
        default: Some("u"),
        group: ShortcutGroup::Listing,
        scopes: scope::LISTING,
    },
    ShortcutMeta {
        action: ShortcutAction::ListingMarkString,
        id: "listing.mark_string",
        zh: "标为字符串",
        en: "Mark as string",
        default: Some("a"),
        group: ShortcutGroup::Listing,
        scopes: scope::LISTING,
    },
    ShortcutMeta {
        action: ShortcutAction::ListingPrototype,
        id: "listing.prototype",
        zh: "编辑函数原型",
        en: "Edit prototype",
        default: Some("y"),
        group: ShortcutGroup::Listing,
        scopes: scope::LISTING,
    },
    ShortcutMeta {
        action: ShortcutAction::ListingUndo,
        id: "listing.undo",
        zh: "撤销",
        en: "Undo",
        default: Some("ctrl-z"),
        group: ShortcutGroup::Listing,
        scopes: scope::LISTING,
    },
    ShortcutMeta {
        action: ShortcutAction::ListingRedo,
        id: "listing.redo",
        zh: "重做",
        en: "Redo",
        default: Some("ctrl-y"),
        group: ShortcutGroup::Listing,
        scopes: scope::LISTING,
    },
    ShortcutMeta {
        action: ShortcutAction::PseudoComment,
        id: "pseudo.comment",
        zh: "行尾注释…",
        en: "Trailing comment…",
        default: Some("/"),
        group: ShortcutGroup::Pseudo,
        scopes: scope::PSEUDO,
    },
    ShortcutMeta {
        action: ShortcutAction::PseudoVar,
        id: "pseudo.var",
        zh: "重命名栈变量…",
        en: "Rename stack variable…",
        default: Some("v"),
        group: ShortcutGroup::Pseudo,
        scopes: scope::PSEUDO,
    },
    ShortcutMeta {
        action: ShortcutAction::PseudoCollapse,
        id: "pseudo.collapse",
        zh: "折叠代码块 / 声明",
        en: "Collapse block / declarations",
        default: Some("-"),
        group: ShortcutGroup::Pseudo,
        scopes: scope::PSEUDO,
    },
    ShortcutMeta {
        action: ShortcutAction::PseudoExpand,
        id: "pseudo.expand",
        zh: "展开代码块 / 声明",
        en: "Expand block / declarations",
        default: Some("+"),
        group: ShortcutGroup::Pseudo,
        scopes: scope::PSEUDO,
    },
    ShortcutMeta {
        action: ShortcutAction::PseudoSelectAll,
        id: "pseudo.select_all",
        zh: "全选伪代码",
        en: "Select all pseudo-code",
        default: Some("ctrl-a"),
        group: ShortcutGroup::Pseudo,
        scopes: scope::PSEUDO,
    },
    ShortcutMeta {
        action: ShortcutAction::ListSearch,
        id: "list.search",
        zh: "搜索当前列表",
        en: "Search current list",
        default: Some("ctrl-f"),
        group: ShortcutGroup::Lists,
        scopes: scope::LISTS,
    },
    ShortcutMeta {
        action: ShortcutAction::AiSend,
        id: "ai.send",
        zh: "发送 AI 提问",
        en: "Send AI prompt",
        default: Some("enter"),
        group: ShortcutGroup::Ai,
        scopes: scope::AI,
    },
];

impl ShortcutAction {
    pub fn meta(self) -> &'static ShortcutMeta {
        &SHORTCUTS[self as usize]
    }

    pub fn id(self) -> &'static str {
        self.meta().id
    }

    pub fn label(self, lang: Lang) -> &'static str {
        let meta = self.meta();
        pick(lang, meta.zh, meta.en)
    }

    pub fn scopes(self) -> u8 {
        self.meta().scopes
    }

    pub fn from_id(id: &str) -> Option<Self> {
        SHORTCUTS
            .iter()
            .find(|meta| meta.id == id)
            .map(|meta| meta.action)
    }

    pub fn default_binding(self) -> Option<KeyChord> {
        self.meta().default.and_then(KeyChord::parse)
    }
}

/// A serializable keyboard chord captured from a GPUI keystroke.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct KeyChord {
    pub key: String,
    #[serde(default)]
    pub ctrl: bool,
    #[serde(default)]
    pub alt: bool,
    #[serde(default)]
    pub shift: bool,
    #[serde(default)]
    pub platform: bool,
    #[serde(default)]
    pub function: bool,
}

impl KeyChord {
    /// Parse the compact GPUI-style syntax used by defaults and tests.
    pub fn parse(source: &str) -> Option<Self> {
        let mut rest = source;
        let mut chord = Self::default();
        loop {
            let lower = rest.to_ascii_lowercase();
            if let Some(next) = lower.strip_prefix("ctrl-") {
                chord.ctrl = true;
                rest = &rest[rest.len() - next.len()..];
            } else if let Some(next) = lower.strip_prefix("alt-") {
                chord.alt = true;
                rest = &rest[rest.len() - next.len()..];
            } else if let Some(next) = lower.strip_prefix("shift-") {
                chord.shift = true;
                rest = &rest[rest.len() - next.len()..];
            } else if let Some(next) = lower
                .strip_prefix("win-")
                .or_else(|| lower.strip_prefix("cmd-"))
                .or_else(|| lower.strip_prefix("super-"))
                .or_else(|| lower.strip_prefix("platform-"))
            {
                chord.platform = true;
                rest = &rest[rest.len() - next.len()..];
            } else if let Some(next) = lower.strip_prefix("fn-") {
                chord.function = true;
                rest = &rest[rest.len() - next.len()..];
            } else {
                break;
            }
        }
        if rest.is_empty() {
            return None;
        }
        chord.key = rest.to_ascii_lowercase();
        Some(chord)
    }

    pub fn from_keystroke(keystroke: &Keystroke) -> Self {
        Self {
            key: keystroke.key.to_ascii_lowercase(),
            ctrl: keystroke.modifiers.control,
            alt: keystroke.modifiers.alt,
            shift: keystroke.modifiers.shift,
            platform: keystroke.modifiers.platform,
            function: keystroke.modifiers.function,
        }
    }

    pub fn matches(&self, keystroke: &Keystroke) -> bool {
        self.key.eq_ignore_ascii_case(&keystroke.key)
            && self.ctrl == keystroke.modifiers.control
            && self.alt == keystroke.modifiers.alt
            && self.shift == keystroke.modifiers.shift
            && self.platform == keystroke.modifiers.platform
            && self.function == keystroke.modifiers.function
    }

    pub fn is_modifier_only(&self) -> bool {
        matches!(
            self.key.as_str(),
            "shift"
                | "control"
                | "ctrl"
                | "alt"
                | "platform"
                | "cmd"
                | "super"
                | "win"
                | "function"
                | "fn"
        )
    }

    pub fn has_modifier(&self) -> bool {
        self.ctrl || self.alt || self.shift || self.platform || self.function
    }

    pub fn is_function_key(&self) -> bool {
        let Some(rest) = self.key.strip_prefix('f') else {
            return false;
        };
        rest.parse::<u8>()
            .is_ok_and(|number| (1..=24).contains(&number))
    }

    /// Human-readable key name for buttons, menus and hints.
    pub fn display(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.ctrl {
            parts.push("Ctrl".to_owned());
        }
        if self.alt {
            parts.push("Alt".to_owned());
        }
        if self.shift {
            parts.push("Shift".to_owned());
        }
        if self.platform {
            parts.push("Win".to_owned());
        }
        if self.function {
            parts.push("Fn".to_owned());
        }
        parts.push(key_label(&self.key));
        parts.join("+")
    }
}

impl fmt::Display for KeyChord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display())
    }
}

fn key_label(key: &str) -> String {
    match key {
        "escape" => "Esc".to_owned(),
        "enter" => "Enter".to_owned(),
        "tab" => "Tab".to_owned(),
        "space" => "Space".to_owned(),
        "backspace" => "Backspace".to_owned(),
        "delete" => "Delete".to_owned(),
        "insert" => "Insert".to_owned(),
        "up" => "↑".to_owned(),
        "down" => "↓".to_owned(),
        "left" => "←".to_owned(),
        "right" => "→".to_owned(),
        "pageup" => "PgUp".to_owned(),
        "pagedown" => "PgDn".to_owned(),
        "home" => "Home".to_owned(),
        "end" => "End".to_owned(),
        "menu" => "Menu".to_owned(),
        other if other.chars().count() == 1 => other.to_ascii_uppercase(),
        other => other.to_ascii_uppercase(),
    }
}

/// The user's overrides on top of [`SHORTCUTS`]. An absent action uses its
/// default; `Some(None)` inside `overrides` means the action is disabled.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shortcuts {
    overrides: BTreeMap<ShortcutAction, Option<KeyChord>>,
}

/// Shared between the shell, the views and the settings window. Writes are
/// rare (a row is saved at a time), so a plain lock is enough.
pub type SharedShortcuts = Arc<RwLock<Shortcuts>>;

pub fn shared(shortcuts: Shortcuts) -> SharedShortcuts {
    Arc::new(RwLock::new(shortcuts))
}

pub fn read(shared: &SharedShortcuts) -> RwLockReadGuard<'_, Shortcuts> {
    shared
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn write(shared: &SharedShortcuts) -> RwLockWriteGuard<'_, Shortcuts> {
    shared
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Shortcuts {
    pub fn from_saved(saved: &BTreeMap<String, Option<KeyChord>>) -> Self {
        let mut config = Self::default();
        for (id, chord) in saved {
            let Some(action) = ShortcutAction::from_id(id) else {
                continue;
            };
            if chord
                .as_ref()
                .is_some_and(|chord| chord.key.is_empty() || chord.is_modifier_only())
            {
                continue;
            }
            if *chord == action.default_binding() {
                continue;
            }
            config.overrides.insert(action, chord.clone());
        }
        config
    }

    /// Only the non-default entries are written to `gpui-state.json`.
    pub fn to_saved(&self) -> BTreeMap<String, Option<KeyChord>> {
        self.overrides
            .iter()
            .filter(|(action, chord)| **chord != action.default_binding())
            .map(|(action, chord)| (action.id().to_owned(), chord.clone()))
            .collect()
    }

    pub fn binding(&self, action: ShortcutAction) -> Option<KeyChord> {
        match self.overrides.get(&action) {
            Some(chord) => chord.clone(),
            None => action.default_binding(),
        }
    }

    pub fn binding_label(&self, action: ShortcutAction) -> String {
        self.binding(action)
            .map(|chord| chord.display())
            .unwrap_or_else(|| "—".to_owned())
    }

    pub fn matches(&self, action: ShortcutAction, keystroke: &Keystroke) -> bool {
        self.binding(action)
            .is_some_and(|chord| chord.matches(keystroke))
    }

    /// First action active in `scope` whose current key matches `keystroke`.
    pub fn action_for(&self, keystroke: &Keystroke, scope_mask: u8) -> Option<ShortcutAction> {
        SHORTCUTS
            .iter()
            .filter(|meta| meta.scopes & scope_mask != 0)
            .find(|meta| self.matches(meta.action, keystroke))
            .map(|meta| meta.action)
    }

    pub fn conflict(&self, action: ShortcutAction, chord: &KeyChord) -> Option<ShortcutAction> {
        SHORTCUTS
            .iter()
            .filter(|meta| meta.action != action)
            .filter(|meta| scopes_overlap(meta.scopes, action.scopes()))
            .find(|meta| self.binding(meta.action).as_ref() == Some(chord))
            .map(|meta| meta.action)
    }

    /// Bind `action` to `chord`. A key already used by an overlapping context is
    /// rejected with that action so the page can name it.
    pub fn set(&mut self, action: ShortcutAction, chord: KeyChord) -> Result<(), ShortcutAction> {
        if chord.key.is_empty() || chord.is_modifier_only() {
            return Err(action);
        }
        if let Some(other) = self.conflict(action, &chord) {
            return Err(other);
        }
        if action.default_binding().as_ref() == Some(&chord) {
            self.overrides.remove(&action);
        } else {
            self.overrides.insert(action, Some(chord));
        }
        Ok(())
    }

    /// Remove the key assignment from `action` without restoring its default.
    pub fn clear(&mut self, action: ShortcutAction) {
        if action.default_binding().is_none() {
            self.overrides.remove(&action);
        } else {
            self.overrides.insert(action, None);
        }
    }

    pub fn reset(&mut self, action: ShortcutAction) {
        self.overrides.remove(&action);
    }

    pub fn reset_all(&mut self) {
        self.overrides.clear();
    }

    pub fn custom_count(&self) -> usize {
        self.overrides
            .iter()
            .filter(|(action, chord)| **chord != action.default_binding())
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord(source: &str) -> KeyChord {
        KeyChord::parse(source).expect("valid chord")
    }

    #[test]
    fn metadata_ids_are_unique_and_match_their_actions() {
        assert_eq!(SHORTCUTS.len(), ShortcutAction::AiSend as usize + 1);
        for (index, meta) in SHORTCUTS.iter().enumerate() {
            assert_eq!(meta.action as usize, index, "{} is out of order", meta.id);
            assert_eq!(meta.action.meta().id, meta.id);
            assert!(!meta.id.is_empty());
            assert_eq!(ShortcutAction::from_id(meta.id), Some(meta.action));
        }
        let mut ids: Vec<&str> = SHORTCUTS.iter().map(|meta| meta.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), SHORTCUTS.len(), "action ids must be unique");
    }

    #[test]
    fn defaults_parse_and_do_not_conflict_in_overlapping_contexts() {
        let config = Shortcuts::default();
        for meta in SHORTCUTS {
            if let Some(default) = meta.default {
                let chord = chord(default);
                assert!(!chord.is_modifier_only(), "{}", meta.id);
                assert_eq!(
                    config.binding(meta.action),
                    Some(chord),
                    "{} default did not parse",
                    meta.id
                );
            }
        }
        for action in SHORTCUTS.iter().map(|meta| meta.action) {
            let Some(binding) = config.binding(action) else {
                continue;
            };
            let other = SHORTCUTS
                .iter()
                .filter(|meta| meta.action > action)
                .filter(|meta| scopes_overlap(meta.scopes, action.scopes()))
                .find(|meta| config.binding(meta.action).as_ref() == Some(&binding));
            assert!(
                other.is_none(),
                "{} shares {binding:?} with {}",
                action.id(),
                other.map(|meta| meta.id).unwrap_or("")
            );
        }
    }

    #[test]
    fn parse_and_display_handle_symbols_and_modifiers() {
        assert_eq!(chord("ctrl--").display(), "Ctrl+-");
        assert_eq!(chord("ctrl-=").display(), "Ctrl+=");
        assert_eq!(chord("shift-f12").display(), "Shift+F12");
        assert_eq!(chord("f5").display(), "F5");
        assert_eq!(chord(";").display(), ";");
        assert_eq!(chord("ctrl-shift-g").display(), "Ctrl+Shift+G");
        assert!(KeyChord::parse("").is_none());
    }

    #[test]
    fn set_rejects_conflicts_and_leave_and_restore_defaults() {
        let mut config = Shortcuts::default();
        assert_eq!(
            config.set(ShortcutAction::ListingGoto, chord("n")),
            Err(ShortcutAction::Rename),
            "N already renames in the listing"
        );
        assert_eq!(
            config.binding(ShortcutAction::ListingGoto),
            Some(chord("g"))
        );

        config
            .set(ShortcutAction::ListingGoto, chord("f4"))
            .unwrap();
        assert_eq!(
            config.binding(ShortcutAction::ListingGoto),
            Some(chord("f4"))
        );
        assert_ne!(
            config.binding(ShortcutAction::ListingGoto),
            ShortcutAction::ListingGoto.default_binding()
        );
        assert_eq!(config.custom_count(), 1);

        let saved = config.to_saved();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved.get("listing.goto"), Some(&Some(chord("f4"))));
        let loaded = Shortcuts::from_saved(&saved);
        assert_eq!(
            loaded.binding(ShortcutAction::ListingGoto),
            Some(chord("f4"))
        );

        config.clear(ShortcutAction::ListingGoto);
        assert_eq!(config.binding(ShortcutAction::ListingGoto), None);
        assert_eq!(
            config.to_saved().get("listing.goto"),
            Some(&None),
            "disabling is persisted explicitly"
        );
        assert_eq!(
            Shortcuts::from_saved(&config.to_saved()).binding(ShortcutAction::ListingGoto),
            None
        );
        config.reset(ShortcutAction::ListingGoto);
        assert_eq!(
            config.binding(ShortcutAction::ListingGoto),
            Some(chord("g"))
        );
        assert!(config.to_saved().is_empty());
    }

    #[test]
    fn contexts_that_never_overlap_may_reuse_a_key() {
        let mut config = Shortcuts::default();
        // Enter follows in the listing and sends in the AI prompt: distinct scopes.
        assert_eq!(
            config.binding(ShortcutAction::ListingFollow),
            Some(chord("enter"))
        );
        assert_eq!(config.binding(ShortcutAction::AiSend), Some(chord("enter")));
        config.set(ShortcutAction::AiSend, chord("enter")).unwrap();
        // Global actions still conflict with every view scope.
        assert_eq!(
            config.set(ShortcutAction::ZoomIn, chord("enter")),
            Err(ShortcutAction::ListingFollow)
        );
    }

    #[test]
    fn unknown_or_stale_saved_entries_are_ignored() {
        let mut saved = BTreeMap::new();
        saved.insert("no.such.action".to_owned(), Some(chord("f4")));
        saved.insert("listing.goto".to_owned(), Some(chord("g")));
        saved.insert(
            "view.copy".to_owned(),
            Some(KeyChord {
                key: String::new(),
                ..Default::default()
            }),
        );
        let config = Shortcuts::from_saved(&saved);
        assert_eq!(
            config.binding(ShortcutAction::ListingGoto),
            Some(chord("g"))
        );
        assert_eq!(config.binding(ShortcutAction::Copy), Some(chord("ctrl-c")));
        assert_eq!(config.custom_count(), 0);
    }
}
