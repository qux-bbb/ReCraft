// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! ReCraft desktop entry point (gpui-kit UI).
//!
//! The only GUI since egui was retired (ADR-019): `recraft.exe` is this binary.
//! See `docs/adr/ADR-019-retire-egui.md`.

#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod ai_settings;
mod caret;
mod disasm;
mod graph;
mod i18n;
mod ime;
mod mcp;
mod mcp_panel;
mod metrics;
mod panes;
mod persist;
mod port_input;
mod pseudo;
mod shell;
mod shortcuts;
mod shortcuts_panel;
mod syntax;
mod text_input;
mod theme;
mod workspace;

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::prelude::*;
use gpui_kit::{Bounds, WindowBounds, WindowOptions, application, init, open_window, px, size};

use crate::shell::Shell;

fn main() {
    // SVG icons (the dock tab × among them) only paint when an asset source is
    // registered; without this every `Icon` draws nothing at all.
    application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            init(cx);
            // IDA-like dark workspace; the component library defaults to following the
            // system theme.
            // Component chrome follows the persisted theme; the app palette is set per window below.
            let state = persist::load();
            let theme_kind = theme::ThemeKind::from_code(
                state.theme.as_deref().unwrap_or(persist::DEFAULT_THEME),
            );
            theme::set_theme(theme_kind);
            Theme::change(
                match theme_kind {
                    theme::ThemeKind::Light => ThemeMode::Light,
                    theme::ThemeKind::Dark => ThemeMode::Dark,
                },
                None,
                cx,
            );
            let bounds = Bounds::centered(None, size(px(state.width), px(state.height)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            };
            open_window(options, cx, |window, cx| {
                cx.new(|cx| Shell::new(window, cx))
            })
            .expect("failed to open the ReCraft window");
            cx.activate(true);
        });
}
