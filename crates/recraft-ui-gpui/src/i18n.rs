// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! UI language (ADR-016 S7).
//!
//! The egui build uses Fluent (`crates/recraft-ui/locales/*.ftl`); this crate
//! starts with an inline table because the strings it renders first are the
//! chrome (menus, pane titles, status bar). `pick` keeps every call site a
//! two-literal choice, so moving a panel to Fluent later is mechanical.
//!
//! Known coupling: `BasePanel::panel_name` doubles as the persisted panel name,
//! so switching language renames saved layouts (ADR-016 risk 4).

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Zh,
    En,
}

impl Lang {
    pub fn from_code(code: &str) -> Self {
        if code.eq_ignore_ascii_case("en") || code.starts_with("en-") {
            Lang::En
        } else {
            Lang::Zh
        }
    }

    /// 0 = Zh, 1 = En (the shared cell panes read).
    pub fn code_u8(self) -> u8 {
        match self {
            Lang::Zh => 0,
            Lang::En => 1,
        }
    }

    pub fn from_u8(value: u8) -> Self {
        if value == 1 { Lang::En } else { Lang::Zh }
    }

    pub fn code(self) -> &'static str {
        match self {
            Lang::Zh => "zh-CN",
            Lang::En => "en-US",
        }
    }

    pub fn other(self) -> Self {
        match self {
            Lang::Zh => Lang::En,
            Lang::En => Lang::Zh,
        }
    }
}

/// Pick the string for the active language.
pub fn pick<T: Copy>(lang: Lang, zh: T, en: T) -> T {
    match lang {
        Lang::Zh => zh,
        Lang::En => en,
    }
}

/// [`pick`] for owned text: formatted messages cannot be `Copy`.
pub fn pick_owned(lang: Lang, zh: impl Into<String>, en: impl Into<String>) -> String {
    match lang {
        Lang::Zh => zh.into(),
        Lang::En => en.into(),
    }
}

/// Read the shared language cell (0 = zh, 1 = en). Panes, the listing and the
/// shell all keep a handle to it so a switch reaches every view on the next frame.
pub fn lang_of(cell: &std::sync::Arc<std::sync::atomic::AtomicU8>) -> Lang {
    Lang::from_u8(cell.load(std::sync::atomic::Ordering::Relaxed))
}

pub fn menus(lang: Lang) -> [&'static str; 9] {
    pick(
        lang,
        [
            "文件", "编辑", "跳转", "搜索", "视图", "选项", "窗口", "MCP", "帮助",
        ],
        [
            "File", "Edit", "Go", "Search", "View", "Options", "Window", "MCP", "Help",
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_round_trips_and_falls_back_to_zh() {
        assert_eq!(Lang::from_code("en-US"), Lang::En);
        assert_eq!(Lang::from_code("en"), Lang::En);
        assert_eq!(Lang::from_code("zh-CN"), Lang::Zh);
        assert_eq!(Lang::from_code(""), Lang::Zh);
        assert_eq!(Lang::En.other(), Lang::Zh);
        assert_eq!(pick(Lang::Zh, "反汇编", "Listing"), "反汇编");
        assert_eq!(pick(Lang::En, "反汇编", "Listing"), "Listing");
    }
}
