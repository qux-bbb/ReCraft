// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Application shell: menu bar, dock workspace, status bar (ADR-016).

use gpui_kit::component::dock::{
    DockArea, DockLayout, DockPlacement, DockSkin, PaneRef, PanelId, PanelStyle,
};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyWindowHandle, App, Bounds, Context, Entity, Focusable as _, Font, IntoElement, Render,
    TestSupportExt, TextRun, TitlebarOptions, WeakEntity, Window, WindowBounds, WindowOptions, div,
    rgb, size,
};

use crate::ai_settings::AiSettingsPanel;
use crate::mcp_panel::McpPanel;
use crate::metrics::px;
use crate::panes::{Pane, PaneView};
use crate::workspace::{AnalysisNotice, Workspace};

use crate::theme::{accent, border, muted, surface_0, surface_1, text};

gpui_kit::actions!(recraft, [AboutTrapTab]);

/// The submenu attached to the open menu-bar dropdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuSubmenu {
    Recent,
    Language,
}

fn action_submenu(action: MenuAction) -> Option<MenuSubmenu> {
    match action {
        MenuAction::Recent => Some(MenuSubmenu::Recent),
        MenuAction::LanguageSubmenu => Some(MenuSubmenu::Language),
        _ => None,
    }
}

/// Outcome of the background half of [`Shell::import_source`]. The decision about
/// an existing sibling project needs the source bytes and possibly a confirmation,
/// so it runs off the UI thread; the shell applies the outcome in one place.
enum ImportOutcome {
    /// The sibling project matches the source, or the user chose to keep it.
    Existing(std::path::PathBuf),
    /// A fresh project was created from the source bytes.
    Imported {
        project: std::path::PathBuf,
        len: usize,
    },
    /// The source could not be read or imported.
    Failed { zh: String, en: String },
}

pub struct Shell {
    area: Entity<DockArea>,
    workspace: Entity<Workspace>,
    #[allow(dead_code)] // used by the pane toggles in the next commit
    panes: Vec<(Pane, Entity<PaneView>)>,
    frames: usize,
    saved: (f32, f32),
    /// Size already written to disk, so the first settled frame is persisted once.
    persisted: (f32, f32),
    /// Focus handle for shell-level shortcuts (F2/F3/…/F9).
    focus: gpui_kit::FocusHandle,
    /// Focus handle of the About card: opening it moves keyboard focus off the
    /// pane underneath so the modal, not the listing, owns the keys.
    about_focus: gpui_kit::FocusHandle,
    /// Who had focus before About opened; closing hands it back.
    about_return_focus: Option<gpui_kit::FocusHandle>,
    /// Last pane a shortcut asked for (tests and debugging).
    pub last_focused: Option<Pane>,
    /// Last pane that actually held keyboard focus, sampled at frame start.
    /// Opening a menu moves focus to the shell, so the Window menu needs this
    /// to keep marking the window the user was in.
    last_pane_focus: Option<Pane>,
    /// The window marked current in the open Window menu; "Close current panel"
    /// closes this pane even if the click itself moved focus underneath the menu.
    window_menu_current: Option<Pane>,
    /// Submenu attached to the open menu-bar dropdown.
    submenu: Option<MenuSubmenu>,
    /// Panel-navigation menu open (View menu).
    /// Index of the open menu-bar dropdown (`None` = closed).
    pub open_menu: Option<usize>,
    /// Last status-bar cursor line; the observer only repaints when it changes.
    last_cursor_row: String,
    /// Analysis state last mirrored from the workspace for status-bar repaints.
    last_analysis_running: bool,
    last_analysis_notice: Option<AnalysisNotice>,
    /// Benchmark hook ran once (it waits for a loaded project).
    bench_done: bool,
    /// The About card is open (帮助 → 关于).
    about_open: bool,
    /// A file drag from the OS is over the window: draw the drop hint.
    drop_hover: bool,
    /// Whole-GUI scale (ADR-017 D3): `Ctrl+=` / `Ctrl+-` / `Ctrl+0`.
    zoom: f32,
    /// Cached recent projects (newest first).
    pub recent: Vec<String>,
    /// The MCP panel's own window (菜单 MCP → MCP 服务器…); `None` while it is closed.
    mcp_window: Option<AnyWindowHandle>,
    /// The panel view inside that window. Weak, because closing the window drops the view;
    /// a failed upgrade is how the shell notices it can open a fresh window.
    mcp_panel: Option<WeakEntity<McpPanel>>,
    /// The AI settings window (AI pane 设置 / 选项 → AI 设置…); `None` while closed.
    ai_window: Option<AnyWindowHandle>,
    /// The keyboard-shortcut settings window (选项 → 快捷键…); `None` while closed.
    shortcuts_window: Option<AnyWindowHandle>,
    /// Last shortcut revision mirrored from the workspace, so label repaints are
    /// triggered when a binding changes in the settings window.
    last_shortcuts_revision: u64,
    /// Keeps the layout subscription alive for the shell's lifetime.
    _dock_subscription: gpui_kit::Subscription,
    /// Follows the workspace currently shown; replaced when `load_project` swaps it.
    _workspace_subscription: gpui_kit::Subscription,
}

/// Diagnostics (`RECRAFT_GPUI_FRAME_LOG=1`): append a marker so the frame log shows how
/// long a click waited before its frame.
pub fn note_click() {
    if std::env::var("RECRAFT_GPUI_FRAME_LOG").is_err() {
        return;
    }
    let path = std::env::var("RECRAFT_GPUI_FRAME_OUT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("recraft-frames.txt"));
    use std::io::Write as _;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = file.write_all(b"CLICK\n");
    }
}

/// Keyboard diagnostics (`RECRAFT_GPUI_KEYLOG=1`): append one line per interesting key
/// event to `%TEMP%\recraft-keylog.txt` (or `RECRAFT_GPUI_KEYLOG_OUT`). Used to tell
/// whether a key reached an element handler or only the app-level binding.
pub fn keylog(line: &str) {
    if std::env::var_os("RECRAFT_GPUI_KEYLOG").is_none() {
        return;
    }
    let path = std::env::var("RECRAFT_GPUI_KEYLOG_OUT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("recraft-keylog.txt"));
    use std::io::Write as _;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{line}");
    }
}
impl Shell {
    /// Production entry: the first CLI argument is opened the way IDA opens the
    /// file named on its command line or dropped onto its shortcut: a project opens
    /// directly, an executable is imported and analysed. Windows Explorer passes
    /// the dropped file as this argument, so dragging onto the exe or a shortcut of
    /// it reaches the same path.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let initial = std::env::args_os().nth(1).map(std::path::PathBuf::from);
        Self::with_initial(window, cx, initial)
    }

    /// Dispatch the initial source like a dropped file: `.rcraft` (and anything
    /// without an import target) opens with the normal constructor, other files
    /// go through [`Self::import_source`] once the shell exists.
    fn with_initial(
        window: &mut Window,
        cx: &mut Context<Self>,
        initial: Option<std::path::PathBuf>,
    ) -> Self {
        match initial {
            Some(path) if Shell::import_project_path(&path).is_some() => {
                let mut shell = Self::new_with(window, cx, None);
                shell.import_source(path, window, cx);
                shell
            }
            initial => Self::new_with(window, cx, initial),
        }
    }

    /// Test/entry variant with an explicit project (no CLI parsing).
    pub fn new_with(
        window: &mut Window,
        cx: &mut Context<Self>,
        initial: Option<std::path::PathBuf>,
    ) -> Self {
        // Publish the saved scale before any `px()` runs: the default dock tree below
        // is built from pixel sizes and must already use the restored zoom.
        let saved_state = crate::persist::load();
        let zoom = crate::metrics::clamp(saved_state.zoom);
        crate::metrics::set_scale(zoom);
        // IDA's Tab flips the listing to the Decompile tab. gpui's default `AppTab`
        // binding is global (`None` context); a context-scoped binding wins in the
        // listing only, so text fields keep Tab traversal (ADR-017 D5).
        cx.bind_keys([gpui_kit::KeyBinding::new(
            "tab",
            crate::disasm::TogglePseudo,
            Some("recraft-listing"),
        )]);
        cx.bind_keys([gpui_kit::KeyBinding::new(
            "tab",
            crate::pseudo::ToggleListing,
            Some("recraft-pseudo"),
        )]);
        // Tab belongs to the About card while it is open: it must not walk out
        // to the panes dimmed behind the modal.
        cx.bind_keys([
            gpui_kit::KeyBinding::new("tab", AboutTrapTab, Some("recraft-about")),
            gpui_kit::KeyBinding::new("shift-tab", AboutTrapTab, Some("recraft-about")),
        ]);
        // The shortcut settings window records Tab / Shift+Tab as bindings instead
        // of letting the default traversal move focus to the panes behind it.
        cx.bind_keys([
            gpui_kit::KeyBinding::new(
                "tab",
                crate::shortcuts_panel::ShortcutCaptureTab,
                Some("recraft-shortcuts"),
            ),
            gpui_kit::KeyBinding::new(
                "shift-tab",
                crate::shortcuts_panel::ShortcutCaptureShiftTab,
                Some("recraft-shortcuts"),
            ),
        ]);
        let (area, skin) = DockSkin::dock_area("recraft-workspace", None, window, cx);
        skin.set_panel_style(PanelStyle::TabBar, cx);
        // ADR-018 P8: IDA shows a × on every tab; the dock hides those by default.
        skin.set_close_button_visible(true, cx);

        // S3: the workspace owns the session; the default pane is its listing.
        let initial_text = initial.as_ref().map(|path| path.display().to_string());
        let workspace = match initial {
            Some(path) => cx.new(|cx| Workspace::open(&path, cx)),
            None => cx.new(Workspace::empty),
        };
        let mut recent = saved_state.recent.clone();
        if workspace.read(cx).has_session()
            && let Some(path) = initial_text
        {
            crate::persist::push_recent(&mut recent, &path);
        }
        // `随 ReCraft 启动`: the panel's auto-start switch starts the hosted MCP server once
        // the window exists (egui's `maybe_auto_start_mcp` does the same at launch).
        workspace.update(cx, |workspace, cx| workspace.maybe_auto_start_mcp(cx));

        // The status bar mirrors the listing cursor and analysis state: repaint only
        // when one of them changes, not on every workspace notification.
        let workspace_subscription = Self::subscribe_workspace(&workspace, cx);

        let mut panes = Vec::new();
        let mut make = |pane: Pane, workspace: Entity<Workspace>, cx: &mut Context<Self>| {
            let entity = cx.new(|cx| PaneView::new(pane, workspace, cx));
            panes.push((pane, entity.clone()));
            entity
        };

        let view = make(Pane::View, workspace.clone(), cx);
        // The graph overview is no longer in the default tab strip (egui has no such tab);
        // the pane stays registered so the View menu can still open it.
        let _graph = make(Pane::GraphOverview, workspace.clone(), cx);
        let pseudo = make(Pane::Pseudo, workspace.clone(), cx);
        let hex = make(Pane::Hex, workspace.clone(), cx);
        let functions = make(Pane::Functions, workspace.clone(), cx);
        let strings = make(Pane::Strings, workspace.clone(), cx);
        let structs = make(Pane::Structs, workspace.clone(), cx);
        let imports = make(Pane::Imports, workspace.clone(), cx);
        let exports = make(Pane::Exports, workspace.clone(), cx);
        let names = make(Pane::Names, workspace.clone(), cx);
        let segments = make(Pane::Segments, workspace.clone(), cx);
        let output = make(Pane::Output, workspace.clone(), cx);
        let ai = make(Pane::Ai, workspace.clone(), cx);

        // IDA-like default workspace: tool column left, documents centre with the
        // output pane underneath, decompiler and hex on the right.
        // ADR-018 P7: the main area is one tab strip — every content pane lives
        // there, and only Functions (left), AI (right) and Output (bottom) stay
        // docked at the edges.
        // The MCP panel is not a dock pane: it lives in its own window, opened
        // from the MCP menu.
        let xrefs = make(Pane::Xrefs, workspace.clone(), cx);
        let graph_first = std::env::var("RECRAFT_GPUI_GRAPH").is_ok();
        let xrefs_tab = std::env::var("RECRAFT_GPUI_XREFS_TAB").is_ok();
        let structs_tab = std::env::var("RECRAFT_GPUI_STRUCTS").is_ok();
        // Screenshot hook: open on the decompile tab (line numbers + syntax colours).
        let decompile_tab = std::env::var("RECRAFT_GPUI_DECOMPILE").is_ok();
        // Screenshot hook: open on the strings tab (IDA's columns).
        let strings_tab = std::env::var("RECRAFT_GPUI_STRINGS_TAB").is_ok();
        // Screenshot hook: open on the IDA-style Imports table.
        let imports_tab = std::env::var("RECRAFT_GPUI_IMPORTS_TAB").is_ok();
        let open_menu = std::env::var("RECRAFT_GPUI_MENUBAR")
            .ok()
            .and_then(|value| value.parse::<usize>().ok());
        // `DockArea::load` rebuilds panels by name, so every pane needs a builder
        // registered before a saved layout can be restored. The builder returns the
        // entity created above: a fresh one would give the dock ids that no longer
        // match `self.panes`, which is what made `select_panel`/`remove_panel` no-ops.
        let mut registry: Vec<Pane> = Pane::all().to_vec();
        registry.push(Pane::Ai);
        crate::mcp_panel::register_launcher(cx, workspace.clone());
        // Both languages are registered: a layout saved in English must reload in
        // English even when the app now starts in Chinese.
        let existing = panes.clone();
        for pane in registry {
            for lang in [crate::i18n::Lang::Zh, crate::i18n::Lang::En] {
                let entity = existing
                    .iter()
                    .find(|(other, _)| *other == pane)
                    .map(|(_, entity)| entity.clone())
                    .expect("every registered pane is created above");
                gpui_kit::component::dock::register_panel(
                    cx,
                    pane.title(lang),
                    move |_ctx, _window, _cx| {
                        gpui_kit::component::dock::panel_handle(entity.clone())
                    },
                );
            }
        }
        let mut main_tabs = DockLayout::tabs()
            .panel(view)
            .panel(pseudo)
            .panel(xrefs)
            .panel(hex)
            .panel(strings)
            .panel(structs)
            .panel(imports)
            .panel(exports);
        if xrefs_tab {
            main_tabs = main_tabs.active_index(2);
        } else if graph_first {
            main_tabs = main_tabs.active_index(8);
        } else if structs_tab {
            main_tabs = main_tabs.active_index(5);
        } else if decompile_tab {
            main_tabs = main_tabs.active_index(1);
        } else if strings_tab {
            main_tabs = main_tabs.active_index(4);
        } else if imports_tab {
            main_tabs = main_tabs.active_index(6);
        }
        let center = DockLayout::v_split()
            .child(main_tabs, None)
            .child(DockLayout::tabs().panel(output), Some(px(180.0)));
        // egui keeps only the functions window on the left; names and segments are
        // available from the View menu.
        let left = DockLayout::tabs().panel(functions);
        let _ = (&names, &segments);
        let right = DockLayout::tabs().panel(ai);

        let layout = DockLayout::h_split()
            .child(left, Some(px(380.0)))
            .child(center, None)
            .child(right, Some(px(380.0)));
        area.update(cx, |area, cx| area.set_center(layout, window, cx));

        // Restore a saved dock tree over the default layout when one exists.
        if let Some(dock) = saved_state.dock.clone() {
            match serde_json::from_value::<gpui_kit::component::dock::DockAreaState>(dock) {
                Ok(state) => {
                    area.update(cx, |area, cx| {
                        if let Err(error) = area.load(state, window, cx) {
                            eprintln!("dock layout not restored: {error}");
                        }
                    });
                }
                Err(error) => eprintln!("dock layout unreadable: {error}"),
            }
        }

        let dock_subscription = cx.subscribe(
            &area,
            |this: &mut Shell, _area, event: &gpui_kit::component::dock::DockEvent, cx| {
                if matches!(event, gpui_kit::component::dock::DockEvent::LayoutChanged) {
                    this.persist_now(cx);
                }
            },
        );

        // The MCP window belongs to this window: closing the main window closes it too, so
        // the app never keeps running with only the panel on screen.
        {
            let shell = cx.weak_entity();
            window.on_window_should_close(cx, move |_, cx| {
                let _ = shell.update(cx, |shell, cx| {
                    // Before the third frame the dock has placeholder bounds and
                    // `saved` is still zero; keep the last good geometry on disk.
                    if shell.frames >= 3 {
                        shell.flush_workspace_state(cx);
                    }
                });
                if let Ok(Some(handle)) = shell.read_with(&*cx, |shell, _| shell.mcp_window) {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
                if let Ok(Some(handle)) = shell.read_with(&*cx, |shell, _| shell.ai_window) {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
                if let Ok(Some(handle)) = shell.read_with(&*cx, |shell, _| shell.shortcuts_window) {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
                true
            });
        }

        Self {
            area,
            workspace,
            panes,
            frames: 0,
            saved: (0.0, 0.0),
            focus: cx.focus_handle(),
            about_focus: cx.focus_handle(),
            about_return_focus: None,
            last_focused: None,
            last_pane_focus: None,
            window_menu_current: None,
            submenu: None,
            open_menu,
            bench_done: false,
            about_open: false,
            drop_hover: false,
            zoom,
            last_cursor_row: String::new(),
            last_analysis_running: false,
            last_analysis_notice: None,
            recent,
            persisted: (0.0, 0.0),
            mcp_window: None,
            mcp_panel: None,
            ai_window: None,
            shortcuts_window: None,
            last_shortcuts_revision: 0,
            _dock_subscription: dock_subscription,
            _workspace_subscription: workspace_subscription,
        }
    }

    /// Watch the open workspace for the two things Shell's chrome mirrors: the
    /// listing cursor and the analysis status. `load_project` swaps the workspace,
    /// so it replaces this subscription with a fresh one for the new entity.
    fn subscribe_workspace(
        workspace: &Entity<Workspace>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Subscription {
        cx.observe(workspace, |this, workspace, cx| {
            let workspace = workspace.read(cx);
            let row = workspace.cursor_status(cx);
            let running = workspace.analysis_running();
            let notice = workspace.analysis_notice().cloned();
            let shortcuts_revision = workspace.shortcuts_revision;
            let shortcuts_changed = shortcuts_revision != this.last_shortcuts_revision;
            let code_views = shortcuts_changed
                .then(|| (workspace.disasm.clone(), workspace.pseudo_view.clone()));
            if row != this.last_cursor_row
                || running != this.last_analysis_running
                || notice != this.last_analysis_notice
                || shortcuts_changed
            {
                this.last_cursor_row = row;
                this.last_analysis_running = running;
                this.last_analysis_notice = notice;
                if shortcuts_changed {
                    this.last_shortcuts_revision = shortcuts_revision;
                }
                // The code views format their shortcut hints themselves; the panes
                // observe the workspace and repaint on their own.
                if let Some((disasm, pseudo)) = code_views {
                    disasm.update(cx, |view, cx| view.relocalize(cx));
                    pseudo.update(cx, |_view, cx| cx.notify());
                }
                cx.notify();
            }
        })
    }

    /// Apply a language choice to every view and persist it for the next launch.
    fn set_language(&mut self, lang: crate::i18n::Lang, cx: &mut Context<Self>) {
        self.workspace.update(cx, |workspace, cx| {
            workspace.lang = lang;
            workspace
                .lang_cell
                .store(lang.code_u8(), std::sync::atomic::Ordering::Relaxed);
            // The listing caches per-language text (graph node titles, the
            // pseudo title), and panes read the cell on their next frame.
            workspace.clear_analysis_cache(cx);
            cx.notify();
        });
        // The listing is its own entity: the workspace notify does not reach it.
        let disasm = self.workspace.read(cx).disasm.clone();
        disasm.update(cx, |view, cx| {
            view.relocalize(cx);
        });
        let pseudo = self.workspace.read(cx).pseudo_view.clone();
        pseudo.update(cx, |_view, cx| cx.notify());
        // Tab labels are the panels' `panel_name`s: repaint the dock so they
        // are read again in the new language.
        self.area.update(cx, |_area, cx| cx.notify());
        self.persist_now(cx);
        cx.notify();
    }

    /// IDA's pane shortcuts: F2 functions, F3 names, F6 imports, F8 segments,
    /// F9 hex, F10 AI, Shift+F12 strings. Selecting by name reuses the key the
    /// dock persists under.
    /// Run one dropdown item.
    fn run_menu_action(&mut self, action: MenuAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            MenuAction::OpenProject => self.open_project_dialog(window, cx),
            MenuAction::ImportFile => self.import_file_dialog(cx),
            MenuAction::CloseProject => self.load_project(None, window, cx),
            MenuAction::Undo => {
                self.workspace
                    .update(cx, |workspace, cx| workspace.undo(cx));
            }
            MenuAction::Redo => {
                self.workspace
                    .update(cx, |workspace, cx| workspace.redo(cx));
            }
            MenuAction::Rename => {
                let disasm = self.workspace.read(cx).disasm.clone();
                disasm.update(cx, |view, cx| view.run_palette(1, cx));
            }
            MenuAction::Comment => {
                let disasm = self.workspace.read(cx).disasm.clone();
                disasm.update(cx, |view, cx| view.run_palette(2, cx));
            }
            MenuAction::XrefsTo => {
                let disasm = self.workspace.read(cx).disasm.clone();
                disasm.update(cx, |view, cx| view.run_palette(3, cx));
            }
            MenuAction::XrefsFrom => {
                let disasm = self.workspace.read(cx).disasm.clone();
                disasm.update(cx, |view, cx| view.run_palette(4, cx));
            }
            MenuAction::Goto => {
                let disasm = self.workspace.read(cx).disasm.clone();
                disasm.update(cx, |view, cx| view.run_palette(0, cx));
            }
            MenuAction::Back => {
                let disasm = self.workspace.read(cx).disasm.clone();
                disasm.update(cx, |view, cx| view.run_palette(6, cx));
            }
            MenuAction::Forward => {
                let disasm = self.workspace.read(cx).disasm.clone();
                disasm.update(cx, |view, cx| view.run_palette(7, cx));
            }
            MenuAction::Filter(kind) => {
                let key = kind.key();
                self.workspace.update(cx, |workspace, cx| {
                    workspace.filters.remove(key);
                    cx.notify();
                });
                self.focus_pane(kind, window, cx);
                self.focus_pane_search(kind, window, cx);
            }
            MenuAction::McpWindow => self.open_mcp_window(window, cx),
            MenuAction::AiSettings => self.open_ai_window(window, cx),
            MenuAction::Shortcuts => self.open_shortcuts_window(window, cx),
            MenuAction::McpStart => self
                .workspace
                .update(cx, |workspace, cx| workspace.mcp_start(cx)),
            MenuAction::McpStop => self
                .workspace
                .update(cx, |workspace, cx| workspace.mcp_stop(cx)),
            #[cfg(feature = "kuna")]
            MenuAction::KunaBackend => {
                self.workspace
                    .update(cx, |workspace, cx| workspace.toggle_kuna_backend(cx));
            }
            MenuAction::Theme => self.toggle_theme(cx),
            MenuAction::Analyze => {
                self.workspace
                    .update(cx, |workspace, cx| workspace.start_analysis(cx));
            }
            MenuAction::CancelAnalysis => {
                self.workspace
                    .update(cx, |workspace, cx| workspace.cancel_analysis(cx));
            }
            MenuAction::ZoomIn => self.zoom_in(cx),
            MenuAction::ZoomOut => self.zoom_out(cx),
            MenuAction::ZoomReset => self.reset_zoom(cx),
            MenuAction::SetLang(lang) => self.set_language(lang, cx),
            // The dropdown handles these entries by opening their submenu; they
            // never run as regular leaf actions.
            MenuAction::Recent | MenuAction::LanguageSubmenu | MenuAction::Separator => {}
            MenuAction::Bytes => {
                let disasm = self.workspace.read(cx).disasm.clone();
                disasm.update(cx, |view, cx| view.run_palette(10, cx));
            }
            MenuAction::ResetLayout => self.reset_layout(window, cx),
            MenuAction::ClosePane => {
                // Close the window the Window menu marks as current, not a stale
                // shortcut target: a pane picked by clicking its tab never went
                // through `focus_pane`. The pane shown as checked when the menu
                // was drawn wins over whatever the mouse-down focused underneath.
                let kind = self
                    .window_menu_current
                    .or_else(|| self.current_pane(window, cx))
                    .unwrap_or(Pane::View);
                self.close_pane(kind, window, cx);
            }
            MenuAction::Focus(kind) => self.focus_pane(kind, window, cx),
            MenuAction::About => {
                self.open_about(window, cx);
                self.workspace.update(cx, |workspace, cx| {
                    workspace.push_log(
                        format!("ReCraft {} · gpui-kit 界面", env!("CARGO_PKG_VERSION")),
                        format!("ReCraft {} · gpui-kit UI", env!("CARGO_PKG_VERSION")),
                    );
                    cx.notify();
                });
            }
        }
        cx.notify();
    }

    /// 帮助 → 关于. The card is an in-window modal: give it keyboard focus and
    /// remember the control underneath so closing can restore it.
    fn open_about(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.about_open {
            return;
        }
        self.about_return_focus = window.focused(cx);
        self.about_open = true;
        window.focus(&self.about_focus, cx);
        cx.notify();
    }

    /// Close About and hand focus back to whoever had it before it opened.
    fn close_about(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.about_open {
            return;
        }
        self.about_open = false;
        // The control may have gone away while the modal was up; in that case
        // fall back to the shell so its shortcuts stay reachable.
        let restore = self
            .about_return_focus
            .take()
            .filter(|handle| handle.is_rendered(window));
        match restore {
            Some(handle) => window.focus(&handle, cx),
            None => window.focus(&self.focus, cx),
        }
        cx.notify();
    }

    /// Switch the palette and the dock chrome between dark and light.
    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        let next = crate::theme::theme().other();
        crate::theme::set_theme(next);
        gpui_kit::component::Theme::change(
            if next == crate::theme::ThemeKind::Light {
                gpui_kit::component::ThemeMode::Light
            } else {
                gpui_kit::component::ThemeMode::Dark
            },
            None,
            cx,
        );
        self.persist_now(cx);
        cx.notify();
    }

    /// Apply a new whole-GUI scale (egui's `Ctrl+=` / `Ctrl+-` / `Ctrl+0`).
    fn set_zoom(&mut self, value: f32, cx: &mut Context<Self>) {
        let next = crate::metrics::clamp(value);
        if (next - self.zoom).abs() < 0.001 {
            return;
        }
        self.zoom = next;
        crate::metrics::set_scale(next);
        self.persist_now(cx);
        cx.notify();
    }

    fn zoom_in(&mut self, cx: &mut Context<Self>) {
        self.set_zoom(self.zoom + crate::metrics::STEP, cx);
    }

    fn zoom_out(&mut self, cx: &mut Context<Self>) {
        self.set_zoom(self.zoom - crate::metrics::STEP, cx);
    }

    fn reset_zoom(&mut self, cx: &mut Context<Self>) {
        self.set_zoom(1.0, cx);
    }

    /// Close a pane (the dock refuses to close the last one in a group).
    fn close_pane(&mut self, kind: Pane, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, entity)) = self
            .panes
            .iter()
            .find(|(other, _)| *other == kind)
            .map(|(_, entity)| (kind, entity.clone()))
        else {
            return;
        };
        self.area
            .update(cx, |area, cx| area.remove_panel(entity, window, cx));
        self.workspace.update(cx, |workspace, cx| {
            workspace.push_log(
                format!("关闭面板 {}", kind.title(crate::i18n::Lang::Zh)),
                format!("Closed pane {}", kind.title(crate::i18n::Lang::En)),
            );
            cx.notify();
        });
    }

    /// Bring `kind` back after it was closed (View menu / shortcuts).
    fn reopen_pane(&mut self, kind: Pane, window: &mut Window, cx: &mut Context<Self>) {
        if self.pane_is_docked(kind, cx) {
            return;
        }
        let Some(entity) = self
            .panes
            .iter()
            .find(|(other, _)| *other == kind)
            .map(|(_, entity)| entity.clone())
        else {
            return;
        };
        self.area.update(cx, |area, cx| {
            area.add_panel(
                entity,
                gpui_kit::component::dock::DockPlacement::Center,
                None,
                window,
                cx,
            );
        });
    }

    /// Whether `kind` still belongs to one of the dock's live layout trees.
    ///
    /// The tab's own × removes the panel inside the dock without going through
    /// [`Self::close_pane`], so the layout — not a parallel list kept by the shell — is
    /// the source of truth for whether the View menu has to add it again.
    fn pane_is_docked(&self, kind: Pane, cx: &App) -> bool {
        let Some((_, panel)) = self.panes.iter().find(|(other, _)| *other == kind) else {
            return false;
        };
        let id = PanelId::from(panel.entity_id());
        [
            DockPlacement::Center,
            DockPlacement::Left,
            DockPlacement::Right,
            DockPlacement::Bottom,
        ]
        .into_iter()
        .filter_map(|placement| self.area.read(cx).layout(placement))
        .any(|tree| tree.panels().any(|other| other == id))
    }

    fn focus_pane(&mut self, kind: Pane, window: &mut Window, cx: &mut Context<Self>) {
        keylog(&format!("focus-pane {kind:?}"));
        if !self.pane_is_docked(kind, cx) {
            self.reopen_pane(kind, window, cx);
        }
        let entity = self
            .panes
            .iter()
            .find(|(other, _)| *other == kind)
            .map(|(_, entity)| entity.clone());
        let Some(entity) = entity else {
            return;
        };
        let id = gpui_kit::component::dock::PanelId::from(entity.entity_id());
        self.area.update(cx, |area, cx| {
            area.select_panel(id, window, cx);
            cx.notify();
        });
        // Selecting a tab does not move keyboard focus; hand it to the view that is now
        // on screen so a second Tab (or any pane shortcut) is handled by that view.
        entity.update(cx, |pane, cx| pane.focus_content(window, cx));
        window.refresh();
        self.last_focused = Some(kind);
        cx.notify();
    }

    /// Panes whose tabs are currently in the dock: the live layout trees, not
    /// the registry of kinds. A closed pane is gone from the tree, so the
    /// Window menu lists only what is actually open. A collapsed side dock is
    /// off screen and does not count.
    fn open_panes(&self, cx: &App) -> Vec<Pane> {
        self.panes_by_region(cx, |tree, open| {
            for id in tree.panels() {
                if let Some((kind, _)) = self
                    .panes
                    .iter()
                    .find(|(_, pane)| PanelId::from(pane.entity_id()) == id)
                    && !open.contains(kind)
                {
                    open.push(*kind);
                }
            }
        })
    }

    /// The tab currently displayed by every tab group, in layout order. Used
    /// as the Window menu's fallback when keyboard focus is not inside a pane
    /// (a fresh window or a restored desktop).
    fn displayed_panes(&self, cx: &App) -> Vec<Pane> {
        self.panes_by_region(cx, |tree, shown| {
            tree.root().walk(&mut |node| {
                let PaneRef::Tabs { panels, active_ix } = node.kind() else {
                    return;
                };
                let Some(id) = panels.get(active_ix) else {
                    return;
                };
                if let Some((kind, _)) = self
                    .panes
                    .iter()
                    .find(|(_, pane)| PanelId::from(pane.entity_id()) == *id)
                {
                    shown.push(*kind);
                }
            });
        })
    }

    /// Walk the dock's open layout trees in a stable region order.
    fn panes_by_region(
        &self,
        cx: &App,
        mut visit: impl FnMut(&gpui_kit::component::dock::PaneTree, &mut Vec<Pane>),
    ) -> Vec<Pane> {
        let area = self.area.read(cx);
        let mut panes = Vec::new();
        for placement in [
            DockPlacement::Center,
            DockPlacement::Left,
            DockPlacement::Right,
            DockPlacement::Bottom,
        ] {
            if placement != DockPlacement::Center && !area.is_dock_open(placement) {
                continue;
            }
            if let Some(tree) = area.layout(placement) {
                visit(tree, &mut panes);
            }
        }
        panes
    }

    /// The dock pane that contains the focused element right now.
    fn focused_pane(&self, window: &Window, cx: &App) -> Option<Pane> {
        // A tab click focuses the panel handle itself before the next frame is
        // drawn, so compare the handles directly as well as through the focus
        // tree of the last completed frame (children such as the listing).
        let focused = window.focused(cx)?;
        self.panes
            .iter()
            .find(|(_, pane)| {
                let handle = pane.read(cx).focus_handle(cx);
                handle == focused || handle.contains_focused(window, cx)
            })
            .map(|(kind, _)| *kind)
    }

    /// The window the user is currently in. Live keyboard focus is the truth;
    /// while a menu is open (it takes focus itself) the last pane seen holding
    /// focus stands in, then the last pane chosen by a menu/shortcut, and
    /// finally the document tab on screen so a fresh or restored desktop still
    /// marks one entry the way the egui UI did.
    fn current_pane(&self, window: &Window, cx: &App) -> Option<Pane> {
        let open = self.open_panes(cx);
        for kind in [
            self.focused_pane(window, cx),
            self.last_pane_focus,
            self.last_focused,
        ]
        .into_iter()
        .flatten()
        {
            if open.contains(&kind) {
                return Some(kind);
            }
        }
        let shown = self.displayed_panes(cx);
        shown
            .iter()
            .copied()
            .find(|kind| {
                !matches!(
                    kind,
                    Pane::Functions | Pane::Output | Pane::Ai | Pane::GraphOverview
                )
            })
            .or_else(|| shown.first().copied())
            .filter(|kind| open.contains(kind))
    }

    /// Finish an explicit Search-menu choice by activating that list's search
    /// box. Selecting a pane or pressing its shortcut only focuses its content;
    /// the search field is otherwise reached solely with Ctrl+F or a click.
    fn focus_pane_search(&mut self, kind: Pane, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entity) = self
            .panes
            .iter()
            .find(|(other, _)| *other == kind)
            .map(|(_, entity)| entity.clone())
        else {
            return;
        };
        entity.update(cx, |pane, cx| {
            pane.focus_search(window, cx);
            cx.notify();
        });
        window.refresh();
        cx.notify();
    }

    /// Where an import lands: `<source>.rcraft`. `None` when the file already is a
    /// project, which is opened directly (egui's `open_path` does the same dispatch).
    fn import_project_path(source: &std::path::Path) -> Option<std::path::PathBuf> {
        let is_project = source
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("rcraft"));
        (!is_project).then(|| source.with_extension("rcraft"))
    }

    /// Native file picker (rfd, carrying egui's filters) → [`Self::import_source`].
    fn import_file_dialog(&mut self, cx: &mut Context<Self>) {
        let lang = self.workspace.read(cx).lang;
        let task = cx.background_executor().spawn(async move {
            rfd::FileDialog::new()
                .add_filter(
                    crate::i18n::pick(lang, "可执行文件 (PE/ELF)", "Executables (PE/ELF)"),
                    &["exe", "dll", "sys", "elf", "so", "bin", "out"],
                )
                .add_filter(crate::i18n::pick(lang, "所有文件", "All files"), &["*"])
                .pick_file()
        });
        cx.spawn(async move |weak, cx| {
            let Some(source) = task.await else {
                return;
            };
            let _ = weak.update_in(cx, |shell, window, cx| {
                shell.import_source(source, window, cx);
            });
        })
        .detach();
    }

    /// Open whatever the user dropped, picked, or named on the command line: a
    /// `.rcraft` project, or a PE/ELF that is first imported into a sibling
    /// `.rcraft` (egui's `open_path` dispatch). Reading and parsing the whole
    /// image, and checking an existing sibling, runs on the background executor.
    fn import_source(
        &mut self,
        source: std::path::PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = Shell::import_project_path(&source) else {
            self.load_project(Some(source), window, cx);
            return;
        };
        let lang = self.workspace.read(cx).lang;
        let task = cx
            .background_executor()
            .spawn(async move { Shell::import_task(source, project, lang) });
        cx.spawn(async move |weak, cx| {
            let outcome = task.await;
            let _ = weak.update_in(cx, |shell, window, cx| {
                shell.finish_import(outcome, window, cx);
            });
        })
        .detach();
    }

    /// Background half of [`Self::import_source`]: read the source once, decide
    /// whether the sibling project still belongs to it, and import when needed.
    fn import_task(
        source: std::path::PathBuf,
        project: std::path::PathBuf,
        lang: crate::i18n::Lang,
    ) -> ImportOutcome {
        let bytes = match std::fs::read(&source) {
            Ok(bytes) => bytes,
            Err(error) => {
                return ImportOutcome::Failed {
                    zh: format!("读取失败：{error}"),
                    en: format!("Read failed: {error}"),
                };
            }
        };
        if project.exists() {
            // IDA asks before reusing a database whose input file has changed;
            // silently showing stale analysis would be worse than asking.
            if !Shell::source_differs(&project, &bytes)
                || !Shell::confirm_reimport(lang, &source, &project)
            {
                return ImportOutcome::Existing(project);
            }
            Shell::remove_project_files(&project);
        }
        match recraft_core::Session::create(&project, &bytes, &mut |_, _| {}, &|| false) {
            Ok(_) => ImportOutcome::Imported {
                project,
                len: bytes.len(),
            },
            Err(error) => ImportOutcome::Failed {
                zh: format!("导入失败：{error}"),
                en: format!("Import failed: {error}"),
            },
        }
    }

    /// Apply the background import's outcome on the UI thread. IDA auto-analyses
    /// a binary as soon as it is loaded, so both branches that open a project
    /// start the pass when the project has no functions yet.
    fn finish_import(
        &mut self,
        outcome: ImportOutcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match outcome {
            ImportOutcome::Existing(project) => {
                self.load_project(Some(project), window, cx);
                self.analyze_imported_project_if_empty(cx);
            }
            ImportOutcome::Imported { project, len } => {
                self.load_project(Some(project.clone()), window, cx);
                self.workspace.update(cx, |workspace, cx| {
                    workspace.push_log(
                        format!("导入 {len} 字节 → {}", project.display()),
                        format!("Imported {len} bytes → {}", project.display()),
                    );
                    cx.notify();
                });
                self.analyze_imported_project_if_empty(cx);
            }
            ImportOutcome::Failed { zh, en } => {
                self.workspace.update(cx, |workspace, cx| {
                    workspace.push_log(zh, en);
                    cx.notify();
                });
            }
        }
    }

    /// Whether the sibling project was imported from different bytes than
    /// `bytes`. A project without a recorded hash cannot be verified, so it
    /// counts as different.
    fn source_differs(project: &std::path::Path, bytes: &[u8]) -> bool {
        use sha2::{Digest as _, Sha256};
        let stored = recraft_core::Session::open(project)
            .ok()
            .and_then(|session| session.source_sha256());
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        let current: String = hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        stored.as_deref() != Some(current.as_str())
    }

    /// Ask before replacing a project whose source file changed. `true` means
    /// re-import and overwrite; `false` keeps the existing project open.
    fn confirm_reimport(
        lang: crate::i18n::Lang,
        source: &std::path::Path,
        project: &std::path::Path,
    ) -> bool {
        let description = crate::i18n::pick_owned(
            lang,
            format!(
                "源文件自上次导入后已变化：\n{}\n\n是否用当前文件重新导入并替换工程 {}？\n\n选择“否”会打开现有工程，其分析结果可能已过期。",
                source.display(),
                project.display()
            ),
            format!(
                "The source file has changed since it was imported:\n{}\n\nRe-import it and replace the project {}?\n\nChoosing No opens the existing project; its analysis may be out of date.",
                source.display(),
                project.display()
            ),
        );
        matches!(
            rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Warning)
                .set_title(crate::i18n::pick_owned(
                    lang,
                    "源文件已变化",
                    "Source file changed"
                ))
                .set_description(description)
                .set_buttons(rfd::MessageButtons::YesNo)
                .show(),
            rfd::MessageDialogResult::Yes
        )
    }

    /// Remove a project and its SQLite sidecars before re-importing over it.
    fn remove_project_files(path: &std::path::Path) {
        let _ = std::fs::remove_file(path);
        for suffix in ["-wal", "-shm"] {
            let mut sidecar = path.as_os_str().to_os_string();
            sidecar.push(suffix);
            let _ = std::fs::remove_file(std::path::PathBuf::from(sidecar));
        }
    }

    /// After an import the workspace must hold analysis data. A fresh project has
    /// none, and a sibling `.rcraft` left by an older build that imported without
    /// analysing is empty too, so start the pass for both. An analysed project
    /// keeps its functions and is left alone.
    fn analyze_imported_project_if_empty(&mut self, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        let should_analyze = {
            let workspace = workspace.read(cx);
            workspace.last_project.is_some()
                && workspace.functions.is_empty()
                && !workspace.analysis_running()
        };
        if should_analyze {
            workspace.update(cx, |workspace, cx| workspace.start_import_analysis(cx));
        }
    }

    /// Native file picker → `load_project` (E3).
    /// Native picker (rfd, carrying egui's filters) → `load_project`.
    fn open_project_dialog(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let lang = self.workspace.read(cx).lang;
        let task = cx.background_executor().spawn(async move {
            rfd::FileDialog::new()
                .add_filter(
                    crate::i18n::pick(lang, "ReCraft 工程", "ReCraft project"),
                    &["rcraft"],
                )
                .add_filter(crate::i18n::pick(lang, "所有文件", "All files"), &["*"])
                .pick_file()
        });
        cx.spawn(async move |weak, cx| {
            let Some(path) = task.await else {
                return;
            };
            let _ = weak.update_in(cx, |shell, window, cx| {
                shell.load_project(Some(path), window, cx);
            });
        })
        .detach();
    }

    /// Swap the whole workspace (open a project, or go back to the empty workspace).
    fn load_project(
        &mut self,
        path: Option<std::path::PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Do not lose the old project's pending view state when the new workspace
        // loads the per-user state file below.
        self.flush_workspace_state(cx);
        // The shortcut window edits the old workspace's shared binding table.
        // Close it before swapping; changes were just flushed to disk.
        if let Some(handle) = self.shortcuts_window.take() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
        let workspace = match &path {
            Some(path) => cx.new(|cx| Workspace::open(path, cx)),
            None => cx.new(Workspace::empty),
        };
        if let Some(path) = &path
            && !workspace.read(cx).has_session()
        {
            // A stale recent entry must not tear down the project that is still
            // open. Report why it failed and drop it from the list.
            let reason = workspace.read(cx).status.clone();
            let failed = path.display().to_string();
            self.recent.retain(|entry| entry != &failed);
            self.workspace.update(cx, |workspace, cx| {
                workspace.push_log(
                    format!("最近工程打开失败：{failed}（{reason}）"),
                    format!("Could not open recent project {failed}: {reason}"),
                );
                cx.notify();
            });
            self.persist_now(cx);
            cx.notify();
            return;
        }
        // The MCP panel is installation-wide (egui's panel is the same window's server): carry
        // its state — and a server that is already listening — to the new workspace instead of
        // leaving the accept loop bound to a workspace nobody can reach any more.
        let carried = self.workspace.update(cx, |old, cx| old.take_mcp(cx));
        workspace.update(cx, |new, cx| new.adopt_mcp(carried, cx));
        // An open MCP window follows the switch: its panel shows the new workspace, and a
        // server that is already listening keeps doing so.
        if let Some(panel) = self.mcp_panel.as_ref().and_then(WeakEntity::upgrade) {
            let workspace = workspace.clone();
            panel.update(cx, |panel, cx| panel.set_workspace(workspace, cx));
        }
        let mut registry: Vec<Pane> = Pane::all().to_vec();
        registry.push(Pane::Ai);
        crate::mcp_panel::register_launcher(cx, workspace.clone());
        // Re-register the builders against the new workspace, so a later
        // `DockArea::load` rebuilds panes that share its session.
        for pane in &registry {
            for lang in [crate::i18n::Lang::Zh, crate::i18n::Lang::En] {
                let ws = workspace.clone();
                let pane = *pane;
                gpui_kit::component::dock::register_panel(
                    cx,
                    pane.title(lang),
                    move |_ctx, _window, cx| {
                        let entity = cx.new(|cx| PaneView::new(pane, ws.clone(), cx));
                        gpui_kit::component::dock::panel_handle(entity)
                    },
                );
            }
        }
        let mut panes = Vec::new();
        for pane in registry {
            panes.push((
                pane,
                cx.new(|cx| PaneView::new(pane, workspace.clone(), cx)),
            ));
        }
        let workspace_subscription = Self::subscribe_workspace(&workspace, cx);
        let layout = layout_from_panes(&panes);
        self.area
            .update(cx, |area, cx| area.set_center(layout, window, cx));
        self.workspace = workspace;
        self.panes = panes;
        self._workspace_subscription = workspace_subscription;
        self.last_cursor_row.clear();
        self.last_analysis_running = false;
        self.last_analysis_notice = None;
        self.last_shortcuts_revision = 0;
        match &path {
            Some(path) => {
                let text = path.display().to_string();
                crate::persist::push_recent(&mut self.recent, &text);
                self.workspace
                    .update(cx, |workspace, _| workspace.last_project = Some(text));
            }
            None => self
                .workspace
                .update(cx, |workspace, _| workspace.last_project = None),
        }
        self.persist_now(cx);
        cx.notify();
    }
    /// Rebuild the default dock tree and forget the saved one (menu bar button).
    fn reset_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let layout = layout_from_panes(&self.panes);
        self.area
            .update(cx, |area, cx| area.set_center(layout, window, cx));
        self.persist_now(cx);
        cx.notify();
    }

    /// Open the MCP panel's window, or raise the one that is already open.
    ///
    /// The panel state lives in the workspace (the server is installation-wide and the MCP
    /// menu can start it without this window), so the window only has to show it; closing the
    /// window leaves the server running and the menu entry reopens a fresh one.
    fn open_mcp_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(handle) = self.mcp_window
            && handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            return;
        }
        let workspace = self.workspace.clone();
        let lang = workspace.read(cx).lang;
        // Centred over this window, the way a dialog opens over its owner.
        let panel_size = size(px(760.0), px(620.0));
        let centre = window.bounds().center();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: gpui_kit::point(
                    centre.x - panel_size.width / 2.0,
                    centre.y - panel_size.height / 2.0,
                ),
                size: panel_size,
            })),
            titlebar: Some(TitlebarOptions {
                title: Some(McpPanel::title(lang).into()),
                ..Default::default()
            }),
            is_resizable: true,
            window_min_size: Some(size(px(560.0), px(320.0))),
            ..Default::default()
        };
        match gpui_kit::open_window(options, cx, move |_window, cx| {
            cx.new(|cx| McpPanel::new(workspace.clone(), cx))
        }) {
            Ok((handle, panel)) => {
                self.mcp_window = Some(handle);
                self.mcp_panel = Some(panel.downgrade());
            }
            Err(error) => {
                self.workspace.update(cx, |workspace, cx| {
                    workspace.push_log(
                        format!("MCP 窗口打开失败：{error}"),
                        format!("Failed to open the MCP window: {error}"),
                    );
                    cx.notify();
                });
            }
        }
    }

    /// Open the AI settings window, or raise the one that is already open. Closing the
    /// window discards its draft; the AI pane stays on screen the whole time.
    fn open_ai_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(handle) = self.ai_window
            && handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            return;
        }
        let workspace = self.workspace.clone();
        let lang = workspace.read(cx).lang;
        let settings_size = size(px(720.0), px(680.0));
        let centre = window.bounds().center();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: gpui_kit::point(
                    centre.x - settings_size.width / 2.0,
                    centre.y - settings_size.height / 2.0,
                ),
                size: settings_size,
            })),
            titlebar: Some(TitlebarOptions {
                title: Some(AiSettingsPanel::title(lang).into()),
                ..Default::default()
            }),
            is_resizable: true,
            window_min_size: Some(size(px(560.0), px(480.0))),
            ..Default::default()
        };
        match gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| AiSettingsPanel::new(workspace.clone(), window, cx))
        }) {
            Ok((handle, _panel)) => {
                self.ai_window = Some(handle);
            }
            Err(error) => {
                self.workspace.update(cx, |workspace, cx| {
                    workspace.push_log(
                        format!("AI 设置窗口打开失败：{error}"),
                        format!("Failed to open the AI settings window: {error}"),
                    );
                    cx.notify();
                });
            }
        }
    }

    /// Open the keyboard-shortcut settings window, or raise the one already open.
    fn open_shortcuts_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(handle) = self.shortcuts_window
            && handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            return;
        }
        let workspace = self.workspace.clone();
        let lang = workspace.read(cx).lang;
        let panel_size = size(px(900.0), px(760.0));
        let centre = window.bounds().center();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: gpui_kit::point(
                    centre.x - panel_size.width / 2.0,
                    centre.y - panel_size.height / 2.0,
                ),
                size: panel_size,
            })),
            titlebar: Some(TitlebarOptions {
                title: Some(crate::shortcuts_panel::ShortcutsPanel::title(lang).into()),
                ..Default::default()
            }),
            is_resizable: true,
            window_min_size: Some(size(px(640.0), px(420.0))),
            ..Default::default()
        };
        match gpui_kit::open_window(options, cx, move |_window, cx| {
            cx.new(|cx| crate::shortcuts_panel::ShortcutsPanel::new(workspace.clone(), cx))
        }) {
            Ok((handle, _panel)) => {
                self.shortcuts_window = Some(handle);
            }
            Err(error) => {
                self.workspace.update(cx, |workspace, cx| {
                    workspace.push_log(
                        format!("快捷键设置窗口打开失败：{error}"),
                        format!("Failed to open the keyboard shortcuts window: {error}"),
                    );
                    cx.notify();
                });
            }
        }
    }

    /// Write window size, graph zoom, language, last project, per-project
    /// functions and the dock tree.
    ///
    /// Skipped for the first frames: the dock measures its slots during the first
    /// layout pass, and dumping before that persists placeholder sizes.
    fn persisted_state(&self, cx: &gpui_kit::App) -> crate::persist::AppState {
        let (width, height) = self.saved;
        let workspace = self.workspace.read(cx);
        let dock = serde_json::to_value(self.area.read(cx).dump(cx)).ok();
        let shortcuts = crate::shortcuts::read(&workspace.shortcuts).to_saved();
        crate::persist::AppState {
            width,
            height,
            graph_zoom: workspace.graph_view.zoom,
            zoom: self.zoom,
            last_project: workspace.last_project.clone(),
            lang: Some(workspace.lang.code().to_owned()),
            theme: Some(crate::theme::theme().code().to_owned()),
            recent: self.recent.clone(),
            last_functions: workspace.project_functions.clone(),
            dock,
            mcp: Some(workspace.mcp.settings.clone()),
            shortcuts,
        }
    }

    fn persist_now(&self, cx: &mut gpui_kit::App) {
        crate::persist::save(&self.persisted_state(cx));
    }

    /// Flush workspace-owned state that gpui-state.json mirrors. Called once a
    /// frame is settled, before swapping projects, and when the window closes.
    fn flush_workspace_state(&mut self, cx: &mut Context<Self>) {
        let dirty = {
            let workspace = self.workspace.read(cx);
            workspace.settings_dirty || workspace.view_dirty
        };
        if !dirty {
            return;
        }
        self.persist_now(cx);
        self.workspace.update(cx, |workspace, _| {
            workspace.settings_dirty = false;
            workspace.view_dirty = false;
        });
    }
}

/// Unscaled menu-bar geometry, shared by the flex row and the dropdown anchor calculation.
/// A title's box is its shaped label plus `MENU_TITLE_PAD_X` on both sides.
const MENU_BAR_PAD_X: f32 = 12.0;
const MENU_BAR_GAP: f32 = 20.0;
const MENU_TITLE_PAD_X: f32 = 8.0;
const MENU_TITLE_HEIGHT: f32 = 24.0;
const MENU_DROPDOWN_WIDTH: f32 = 240.0;
const MENU_DROPDOWN_EDGE: f32 = 8.0;

/// Hover wash for a menu row. Disabled rows stay inert and keep their normal surface.
fn menu_hover_color(palette: crate::theme::Palette, enabled: bool) -> Option<u32> {
    enabled.then_some(palette.surface_2)
}

/// Width taken by one title box plus the flex gap that follows it.
fn menu_title_advance(label_width: f32, scale: f32) -> f32 {
    label_width + (2.0 * MENU_TITLE_PAD_X + MENU_BAR_GAP) * scale
}

/// Shaped width of one menu-bar title at the bar's 13 px text size. The flex row adds
/// the title's horizontal padding around this label; the dropdown anchor accounts for it.
fn menu_title_width(window: &mut Window, label: &str) -> f32 {
    let run = TextRun {
        len: label.len(),
        font: Font::default(),
        // Only the family and size shape the run, so the colour cannot move the width.
        color: gpui_kit::hsla(0.0, 0.0, 0.0, 1.0),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window
        .text_system()
        .layout_line(label, px(13.0), std::slice::from_ref(&run), None);
    line.width.as_f32()
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The scale is thread-local (see `metrics`): publish this window's value for
        // every `px()` in this frame, including the panes rendered below.
        crate::metrics::set_scale(self.zoom);
        self.frames += 1;
        // Remember the pane holding keyboard focus before anything else in
        // this frame can move it. Clicking the menu bar gives the shell focus
        // (gpui transfers focus to the nearest tracked ancestor), so without
        // this sample an open Window menu could not tell which pane the user
        // was in.
        if let Some(kind) = self.focused_pane(window, cx) {
            self.last_pane_focus = Some(kind);
        }
        // The frozen "current window" only lives while the Window menu is open.
        if self.open_menu != Some(6) {
            self.window_menu_current = None;
        }

        // IDA and egui open on the listing; with no project that tab hosts the
        // welcome page. A restored dock layout can be left on another tab
        // (strings, hex, …), which would then be the first thing shown instead,
        // so the first frame pulls the listing back. Later frames leave the tab
        // the user picks alone.
        if self.frames == 1 && !self.workspace.read(cx).has_session() {
            self.focus_pane(Pane::View, window, cx);
        }

        // Screenshot hook: open the MCP panel's window on the first frame
        // (`RECRAFT_GPUI_MCP=1`; pair it with `RECRAFT_GPUI_MCP_SHOT` to capture it).
        if self.frames == 1 && std::env::var("RECRAFT_GPUI_MCP").is_ok() {
            let shell = cx.entity().downgrade();
            window.defer(cx, move |window, cx| {
                shell
                    .update(cx, |shell, cx| shell.open_mcp_window(window, cx))
                    .ok();
            });
        }
        // Screenshot hook: open the AI settings window on the first frame
        // (`RECRAFT_GPUI_AI_SETTINGS=1`; pair it with `RECRAFT_GPUI_AI_SETTINGS_SHOT`).
        if self.frames == 1 && std::env::var("RECRAFT_GPUI_AI_SETTINGS").is_ok() {
            let shell = cx.entity().downgrade();
            window.defer(cx, move |window, cx| {
                shell
                    .update(cx, |shell, cx| shell.open_ai_window(window, cx))
                    .ok();
            });
        }
        // The old "MCP" dock tab (kept as a launcher for saved layouts) asks for the same
        // window. Deferred: opening a window from inside a frame would re-enter the renderer.
        if self.workspace.read(cx).request_mcp_window {
            self.workspace
                .update(cx, |workspace, _| workspace.request_mcp_window = false);
            let shell = cx.entity().downgrade();
            window.defer(cx, move |window, cx| {
                shell
                    .update(cx, |shell, cx| shell.open_mcp_window(window, cx))
                    .ok();
            });
        }
        // The AI pane's gear and status line ask for the settings window. Deferred for
        // the same reason as the MCP launcher: never open a window inside a frame.
        if self.workspace.read(cx).request_ai_window {
            self.workspace
                .update(cx, |workspace, _| workspace.request_ai_window = false);
            let shell = cx.entity().downgrade();
            window.defer(cx, move |window, cx| {
                shell
                    .update(cx, |shell, cx| shell.open_ai_window(window, cx))
                    .ok();
            });
        }

        // Frame pacing log (`RECRAFT_GPUI_FRAME_LOG=1`): the exe has no console, so the
        // intervals go to %TEMP%\recraft-frames.txt. A click that "feels slow" either
        // spends time in the handler or waits for the next frame; this tells which.
        if std::env::var("RECRAFT_GPUI_FRAME_LOG").is_ok() {
            static LAST: std::sync::OnceLock<std::sync::Mutex<Option<std::time::Instant>>> =
                std::sync::OnceLock::new();
            let slot = LAST.get_or_init(|| std::sync::Mutex::new(None));
            let now = std::time::Instant::now();
            let mut guard = slot.lock().unwrap();
            if let Some(previous) = *guard {
                let gap = now.duration_since(previous);
                {
                    let path = std::env::var("RECRAFT_GPUI_FRAME_OUT")
                        .map(std::path::PathBuf::from)
                        .unwrap_or_else(|_| std::env::temp_dir().join("recraft-frames.txt"));
                    let line = format!("frame {}: last gap {gap:?}\n", self.frames);
                    use std::io::Write as _;
                    if let Ok(mut file) = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(path)
                    {
                        let _ = file.write_all(line.as_bytes());
                    }
                }
            }
            *guard = Some(now);
            // Keep frames coming so the log measures the renderer, not the idle gaps.
            window.request_animation_frame();
        }

        // Remember the window size (and graph zoom) across launches. The first
        // frame also records the default dock tree, so a layout exists to restore.
        let bounds = window.bounds();
        let width = bounds.size.width.as_f32();
        let height = bounds.size.height.as_f32();
        if (width - self.saved.0).abs() > 2.0 || (height - self.saved.1).abs() > 2.0 {
            self.saved = (width, height);
        }
        // Wait for the dock to measure its slots before writing, then write once.
        if self.frames >= 3 && self.saved != self.persisted {
            self.persisted = self.saved;
            self.persist_now(cx);
        }

        self.workspace
            .update(cx, |workspace, cx| workspace.poll_ai(cx));
        // The agent worker cannot wake GPUI, and a notification issued while this
        // frame is drawn does not schedule another one. Keep frames coming while a
        // question is in flight so streamed reasoning and content deltas are painted
        // as they arrive instead of waiting for the next mouse or keyboard event.
        // `busy` clears on Answer/Error, which ends the chain on the final frame.
        // Refresh the window explicitly: `request_animation_frame` only re-notifies
        // the current view and did not repaint this window while the real agent was
        // running; `refresh` also bypasses the cached view.
        if self.workspace.read(cx).ai.busy {
            window.on_next_frame(|window, _cx| window.refresh());
        }
        self.workspace
            .update(cx, |workspace, cx| workspace.poll_strings_job(cx));
        let analysis_finished = self
            .workspace
            .update(cx, |workspace, cx| workspace.poll_analysis(cx));
        // Analysis runs on a worker thread: keep frames coming so the result lands without
        // waiting for the next input event, and the status clock ticks while it runs.
        if analysis_finished {
            // The result landed during this draw, so notifications sent to the panes
            // and their child views are too late for this frame. A plain animation
            // frame only notifies the root view and would reuse those cached views;
            // the follow-up frame must force a full refresh.
            window.on_next_frame(|window, _cx| window.refresh());
        } else if self.workspace.read(cx).analysis_running() {
            window.request_animation_frame();
        }
        let kuna_finished = self
            .workspace
            .update(cx, |workspace, cx| workspace.poll_kuna(cx));
        if kuna_finished {
            window.on_next_frame(|window, _cx| window.refresh());
        } else if self.workspace.read(cx).kuna_running() {
            window.request_animation_frame();
        }
        // A hosted MCP server that died must stop claiming to listen.
        self.workspace
            .update(cx, |workspace, cx| workspace.poll_mcp_server(cx));
        // Pane edits to persisted settings (MCP transport/port/token/…) and a
        // changed function land on disk once. Same frame guard as the size write:
        // the dock has not measured its slots before that.
        if self.frames >= 3 {
            self.flush_workspace_state(cx);
        }
        // Another connection (MCP server, second GUI) may have committed.
        if self.frames.is_multiple_of(30) {
            self.workspace
                .update(cx, |workspace, cx| workspace.check_external_changes(cx));
        }

        // Commands the listing view raised (X / Ctrl+J / follow) need the session.
        self.workspace
            .update(cx, |workspace, cx| workspace.handle_commands(cx));

        // Paging: the listing raises `want_earlier` at its top and `want_more` near its
        // bottom; only the workspace can fetch the pages around the loaded window.
        let want_earlier = self.workspace.update(cx, |workspace, cx| {
            workspace
                .disasm
                .update(cx, |disasm, _| disasm.take_want_earlier())
        });
        if want_earlier {
            self.workspace
                .update(cx, |workspace, cx| workspace.extend_up(cx));
        }
        let want_more = self.workspace.read(cx).disasm.read(cx).want_more();
        if want_more {
            self.workspace
                .update(cx, |workspace, cx| workspace.extend(cx));
        }

        // Screenshot hook: open the About card on the first frame.
        if self.frames == 1 && std::env::var("RECRAFT_GPUI_ABOUT").is_ok() {
            self.open_about(window, cx);
        }

        // Benchmark hook: time cold and warm jumps in the real window. The exe is a
        // GUI-subsystem binary, so stderr goes nowhere; write the numbers to a file.
        if !self.bench_done && std::env::var("RECRAFT_GPUI_BENCH_JUMP").is_ok() {
            let addrs: Vec<u64> = self
                .workspace
                .read(cx)
                .functions
                .iter()
                .take(5)
                .map(|row| row.0)
                .collect();
            if !addrs.is_empty() {
                self.bench_done = true;
                let mut report = String::new();
                for addr in addrs {
                    let started = std::time::Instant::now();
                    self.workspace.update(cx, |workspace, cx| {
                        workspace.jump_to(recraft_common::Address(addr), cx);
                    });
                    let cold = started.elapsed();
                    let again = std::time::Instant::now();
                    self.workspace.update(cx, |workspace, cx| {
                        workspace.jump_to(recraft_common::Address(addr), cx);
                    });
                    let warm = again.elapsed();
                    report.push_str(&format!("{addr:016X}: cold {cold:?} warm {warm:?}\n"));
                }
                let path = std::env::var("RECRAFT_GPUI_BENCH_OUT")
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(|_| std::env::temp_dir().join("recraft-bench.txt"));
                let _ = std::fs::write(&path, report);
            }
        }
        // Screenshot hook: close the optional panes so the tab strip fits and the close
        // buttons stay on screen.
        if self.frames == 1 && std::env::var("RECRAFT_GPUI_FEW_TABS").is_ok() {
            for kind in [Pane::Strings, Pane::Structs, Pane::Imports, Pane::Exports] {
                self.close_pane(kind, window, cx);
            }
        }
        // Verification hook: `RECRAFT_GPUI_SHOT=<png>` renders the shell, saves the
        // frame through the renderer (PrintWindow cannot read a DirectX surface) and
        // exits. test-support is on, so `render_to_image` exists.
        if let Ok(path) = std::env::var("RECRAFT_GPUI_SHOT") {
            if self.frames >= 6 {
                match window.render_to_image() {
                    Ok(img) => {
                        println!("shot: {}x{} -> {path}", img.width(), img.height());
                        let _ = img.save(&path);
                    }
                    Err(e) => println!("shot failed: {e:#}"),
                }
                std::process::exit(0);
            }
            window.request_animation_frame();
        }
        // Same hook for the MCP window (`RECRAFT_GPUI_MCP_SHOT=<png>`), which is a second
        // window and therefore not what `window` above belongs to.
        if let Ok(path) = std::env::var("RECRAFT_GPUI_MCP_SHOT") {
            if self.frames >= 6 {
                if let Some(handle) = self.mcp_window {
                    match handle.update(cx, |_, window, _| window.render_to_image()) {
                        Ok(Ok(img)) => {
                            println!("mcp shot: {}x{} -> {path}", img.width(), img.height());
                            let _ = img.save(&path);
                        }
                        Ok(Err(error)) => println!("mcp shot failed: {error:#}"),
                        Err(error) => println!("mcp shot failed: {error:#}"),
                    }
                }
                std::process::exit(0);
            }
            window.request_animation_frame();
        }
        // Same hook for the AI settings window (`RECRAFT_GPUI_AI_SETTINGS_SHOT=<png>`).
        if let Ok(path) = std::env::var("RECRAFT_GPUI_AI_SETTINGS_SHOT") {
            if self.frames >= 6 {
                if let Some(handle) = self.ai_window {
                    match handle.update(cx, |_, window, _| window.render_to_image()) {
                        Ok(Ok(img)) => {
                            println!(
                                "ai settings shot: {}x{} -> {path}",
                                img.width(),
                                img.height()
                            );
                            let _ = img.save(&path);
                        }
                        Ok(Err(error)) => println!("ai settings shot failed: {error:#}"),
                        Err(error) => println!("ai settings shot failed: {error:#}"),
                    }
                }
                std::process::exit(0);
            }
            window.request_animation_frame();
        }

        // The dock paints its panels in a deferred pass that ignores ancestor clipping,
        // so it is given an explicit height that stops above the status bar.
        // The welcome page cannot reach the shell, so it queues its request here.
        let welcome = self
            .workspace
            .update(cx, |workspace, _cx| workspace.pending_request.take());
        match welcome {
            Some(crate::workspace::WelcomeRequest::OpenProject) => {
                self.open_project_dialog(window, cx)
            }
            Some(crate::workspace::WelcomeRequest::ImportFile) => self.import_file_dialog(cx),
            Some(crate::workspace::WelcomeRequest::OpenRecent(path)) => {
                self.load_project(Some(path), window, cx)
            }
            None => {}
        }

        // Panes cannot reach the dock: a double-clicked list row asks for the pane
        // that shows its address (the Strings window opens the listing).
        let focus_request = self
            .workspace
            .update(cx, |workspace, _cx| workspace.focus_request.take());
        if let Some(kind) = focus_request {
            keylog(&format!("focus-request {kind:?}"));
            // The request arrives from the command bus, which is drained inside this
            // render pass. Selecting the panel here would update the dock's tree after
            // its tab strip was already painted, and the strip's own notify would land
            // in the same frame (so no repaint followed — the active tab stayed on the
            // old one). Defer to the end of the frame so the change is a normal edit.
            let shell = cx.entity().downgrade();
            window.defer(cx, move |window, cx| {
                let _ = shell.update(cx, |shell, cx| shell.focus_pane(kind, window, cx));
            });
        }

        let has_nav = !self.workspace.read(cx).nav.is_empty();
        let scale = crate::metrics::scale();
        let band_h = if has_nav { 40.0 * scale } else { 0.0 };
        let body_h =
            (window.viewport_size().height.as_f32() - 34.0 * scale - band_h - 24.0 * scale)
                .max(80.0 * scale);
        let lang = self.workspace.read(cx).lang;
        let status = self.workspace.read(cx).status_text(lang);
        // ADR-018 P1: address-space navigation band + five-colour legend.
        let nav = self.workspace.read(cx).nav.clone();
        let band = if nav.is_empty() {
            div()
        } else {
            let width = window.viewport_size().width.as_f32() - 16.0;
            let mut strip = div()
                .relative()
                .h(px(12.0))
                .w_full()
                .rounded_sm()
                .bg(rgb(surface_1()))
                .overflow_hidden();
            for (start, end, kind) in &nav.segments {
                let left = nav.position(*start) * width;
                let right = nav.position(*end) * width;
                let color = match kind {
                    crate::workspace::NavKind::Instruction => crate::theme::nav_instruction(),
                    crate::workspace::NavKind::Data => crate::theme::nav_data(),
                    crate::workspace::NavKind::Unexplored => crate::theme::nav_unexplored(),
                };
                strip = strip.child(
                    div()
                        .absolute()
                        .top(px(0.0))
                        .left(px(left))
                        .w(px((right - left).max(1.0)))
                        .h_full()
                        .bg(rgb(color)),
                );
            }
            for (start, end) in &nav.functions {
                let left = nav.position(*start) * width;
                let right = nav.position(*end) * width;
                strip = strip.child(
                    div()
                        .absolute()
                        .top(px(0.0))
                        .left(px(left))
                        .w(px((right - left).max(1.0)))
                        .h(px(6.0))
                        .bg(rgb(crate::theme::nav_function())),
                );
            }
            for addr in &nav.externals {
                let left = nav.position(*addr) * width;
                strip = strip.child(
                    div()
                        .absolute()
                        .top(px(0.0))
                        .left(px(left))
                        .w(px(1.0))
                        .h_full()
                        .bg(rgb(crate::theme::nav_external())),
                );
            }
            let legend = div()
                .flex()
                .items_center()
                .gap_3()
                .px_2()
                .text_size(px(10.5))
                .text_color(rgb(muted()))
                .child(legend_item(
                    crate::theme::nav_function(),
                    crate::i18n::pick(lang, "常函数", "Functions"),
                ))
                .child(legend_item(
                    crate::theme::nav_instruction(),
                    crate::i18n::pick(lang, "指令", "Instructions"),
                ))
                .child(legend_item(
                    crate::theme::nav_data(),
                    crate::i18n::pick(lang, "数据", "Data"),
                ))
                .child(legend_item(
                    crate::theme::nav_unexplored(),
                    crate::i18n::pick(lang, "未探索", "Unexplored"),
                ))
                .child(legend_item(
                    crate::theme::nav_external(),
                    crate::i18n::pick(lang, "外部符号", "Externals"),
                ));
            div()
                .flex()
                .flex_col()
                .gap_1()
                .h(px(40.0))
                .flex_none()
                .px_2()
                .py_1()
                .bg(rgb(surface_1()))
                .border_b_1()
                .border_color(rgb(border()))
                .child(strip)
                .child(legend)
        };
        let menu_dropdown = match self.open_menu {
            Some(index) => {
                let left = self.menu_anchor_x(window, lang, index);
                let mut list = div()
                    .absolute()
                    .top(px(38.0))
                    .left(px(left))
                    .w(px(240.0))
                    .flex()
                    .flex_col()
                    // The dropdown owns the pointer across its whole surface. Without
                    // this a click on a disabled row (or the padding around the rows)
                    // falls through to whatever widget happens to sit behind the menu.
                    .occlude()
                    .bg(rgb(surface_1()))
                    .border_1()
                    .border_color(rgb(border()))
                    .rounded_sm()
                    .text_size(px(11.5))
                    .text_color(rgb(text()));
                let shortcut_store = self.workspace.read(cx).shortcuts.clone();
                let active_shortcuts = crate::shortcuts::read(&shortcut_store);
                let mut items = menu_items_with(index, lang, Some(&active_shortcuts));
                let has_project = self.workspace.read(cx).has_session();
                let palette = crate::theme::palette();
                if index == 5 {
                    // 选项: one slot that starts the re-analysis, then asks to cancel it
                    // (egui shows the same item as a progress + Cancel row).
                    let running = self.workspace.read(cx).analysis_running();
                    items.push((
                        crate::i18n::pick(
                            lang,
                            if running {
                                "取消分析"
                            } else {
                                "重新分析"
                            },
                            if running {
                                "Cancel analysis"
                            } else {
                                "Re-analyse"
                            },
                        )
                        .to_owned(),
                        if running {
                            MenuAction::CancelAnalysis
                        } else {
                            MenuAction::Analyze
                        },
                    ));
                }
                // The Window menu is the one dynamic dropdown: its leading
                // entries are the dock tabs that are open right now. The
                // View menu stays the catalogue of kinds to open.
                let open_windows = (index == 6).then(|| self.open_panes(cx));
                let mut active_window = self.window_menu_current;
                if let Some(open) = &open_windows {
                    // Freeze "current window" when the menu first appears. A
                    // mouse-down on a menu row can move focus to the pane under
                    // the dropdown before the click runs; the check mark and
                    // "Close current panel" must keep naming the window the
                    // user saw when opening the menu.
                    if !active_window.is_some_and(|kind| open.contains(&kind)) {
                        active_window = self.current_pane(window, cx);
                        self.window_menu_current = active_window;
                    }
                    items = window_menu_items(open, lang);
                }
                let recent_row = items
                    .iter()
                    .position(|(_, action)| matches!(action, MenuAction::Recent));
                let language_row = items
                    .iter()
                    .position(|(_, action)| matches!(action, MenuAction::LanguageSubmenu));
                for (item_index, (label, action)) in items.into_iter().enumerate() {
                    if matches!(action, MenuAction::Separator) {
                        list = list.child(
                            div()
                                .id(("menu-separator", item_index))
                                .test_support()
                                .mx_2()
                                .my(px(3.0))
                                .h(px(1.0))
                                .bg(rgb(border())),
                        );
                        continue;
                    }
                    let window_item = index == 6 && matches!(action, MenuAction::Focus(_));
                    let checked = matches!(
                        action,
                        MenuAction::Focus(kind) if index == 6 && Some(kind) == active_window
                    );
                    let enabled = menu_action_enabled(action, has_project);
                    let submenu = action_submenu(action);
                    let hover_color = menu_hover_color(palette, enabled);
                    let mut row = div()
                        .id(("menu-item", item_index))
                        .test_support()
                        .h(px(22.0))
                        .px_2()
                        .flex()
                        .items_center()
                        // A hovered sibling closes the submenu; leaving the parent
                        // row towards the submenu itself does not.
                        .on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
                            if *hovered && this.submenu != submenu {
                                this.submenu = submenu;
                                cx.notify();
                            }
                        }))
                        // IDA leaves `Reanalyze program` unavailable until a database
                        // is loaded; a disabled entry stays visible but muted and inert.
                        .when(enabled, |item| {
                            if let Some(submenu) = submenu {
                                item.cursor_pointer()
                                    .justify_between()
                                    .on_click(cx.listener(move |this, _event, _window, cx| {
                                        this.submenu = Some(submenu);
                                        cx.notify();
                                    }))
                            } else {
                                item.cursor_pointer().on_click(cx.listener(
                                    move |this, _event, window, cx| {
                                        this.open_menu = None;
                                        this.submenu = None;
                                        this.run_menu_action(action, window, cx);
                                    },
                                ))
                            }
                        })
                        .when(!enabled, |item| item.text_color(rgb(muted())))
                        .when_some(hover_color, |item, color| {
                            item.hover(move |style| style.bg(rgb(color)))
                        })
                        .aria_label(label.clone())
                        .when(window_item, |item| item.aria_selected(checked));
                    row = if submenu.is_some() {
                        row.child(label)
                            .child(div().text_color(rgb(muted())).child("›"))
                    } else if window_item {
                        // IDA marks the current window with a check mark; the
                        // fixed-width slot keeps every label aligned.
                        row.child(
                            div()
                                .w(px(14.0))
                                .flex_none()
                                .text_color(rgb(accent()))
                                .when(checked, |slot| slot.child("✓")),
                        )
                        .child(label)
                    } else {
                        row.child(label)
                    };
                    list = list.child(row);
                }
                if let Some(row_index) =
                    recent_row.filter(|_| self.submenu == Some(MenuSubmenu::Recent))
                {
                    let hover_color = menu_hover_color(palette, true);
                    let mut submenu = div()
                        .id("recent-submenu")
                        .test_support()
                        .absolute()
                        .top(px(22.0 * row_index as f32))
                        .left(px(238.0))
                        .w(px(360.0))
                        .flex()
                        .flex_col()
                        .bg(rgb(surface_1()))
                        .border_1()
                        .border_color(rgb(border()))
                        .rounded_sm()
                        .text_size(px(11.5))
                        .text_color(rgb(text()))
                        .occlude();
                    if self.recent.is_empty() {
                        submenu = submenu.child(div().p_2().text_color(rgb(muted())).child(
                            crate::i18n::pick(lang, "还没有打开过工程", "No recent projects"),
                        ));
                    }
                    for (recent_index, entry) in self.recent.clone().into_iter().enumerate() {
                        let path = std::path::PathBuf::from(entry.clone());
                        submenu = submenu.child(
                            div()
                                .id(("recent-item", recent_index))
                                .test_support()
                                .aria_label(entry.clone())
                                .h(px(22.0))
                                .px_2()
                                .flex()
                                .items_center()
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .cursor_pointer()
                                .when_some(hover_color, |item, color| {
                                    item.hover(move |style| style.bg(rgb(color)))
                                })
                                .on_click(cx.listener(move |this, _event, window, cx| {
                                    this.open_menu = None;
                                    this.submenu = None;
                                    this.load_project(Some(path.clone()), window, cx);
                                }))
                                .child(entry),
                        );
                    }
                    list = list.child(submenu);
                }
                if let Some(row_index) =
                    language_row.filter(|_| self.submenu == Some(MenuSubmenu::Language))
                {
                    let current = self.workspace.read(cx).lang;
                    let palette = crate::theme::palette();
                    let hover_color = menu_hover_color(palette, true);
                    let mut submenu = div()
                        .id("language-submenu")
                        .test_support()
                        .absolute()
                        .top(px(22.0 * row_index as f32))
                        .left(px(238.0))
                        .w(px(140.0))
                        .flex()
                        .flex_col()
                        .bg(rgb(surface_1()))
                        .border_1()
                        .border_color(rgb(border()))
                        .rounded_sm()
                        .text_size(px(11.5))
                        .text_color(rgb(text()))
                        .occlude();
                    for (language_index, (label, action)) in
                        language_menu_items().into_iter().enumerate()
                    {
                        let selected = action == MenuAction::SetLang(current);
                        let aria_label = label.clone();
                        submenu = submenu.child(
                            div()
                                .id(("language-item", language_index))
                                .test_support()
                                .aria_label(aria_label)
                                .h(px(22.0))
                                .px_2()
                                .flex()
                                .items_center()
                                .cursor_pointer()
                                .when(selected, |item| {
                                    item.text_color(rgb(accent()))
                                        .font_weight(gpui_kit::FontWeight::BOLD)
                                })
                                .when_some(hover_color, |item, color| {
                                    item.hover(move |style| style.bg(rgb(color)))
                                })
                                .on_click(cx.listener(move |this, _event, window, cx| {
                                    this.open_menu = None;
                                    this.submenu = None;
                                    this.run_menu_action(action, window, cx);
                                }))
                                .child(label),
                        );
                    }
                    list = list.child(submenu);
                }
                list
            }
            None => div(),
        };
        let lang = self.workspace.read(cx).lang;
        let focus = self.focus.clone();
        div()
            .size_full()
            .flex()
            .flex_col()
            // Docked panels can want more height than the shell has; clip the overflow
            // so they never paint over the status bar.
            .overflow_hidden()
            .bg(rgb(surface_0()))
            .text_color(rgb(text()))
            .track_focus(&focus)
            .on_key_down(
                cx.listener(|this, event: &gpui_kit::KeyDownEvent, window, cx| {
                    if event.keystroke.key == "tab" {
                        keylog("shell-keydown tab");
                    }
                    use crate::shortcuts::ShortcutAction as A;
                    let shortcuts = this.workspace.read(cx).shortcuts.clone();
                    let action = crate::shortcuts::read(&shortcuts)
                        .action_for(&event.keystroke, crate::shortcuts::scope::GLOBAL);
                    let Some(action) = action else {
                        return;
                    };
                    let pane = match action {
                        A::PaneListing => Some(Pane::View),
                        A::PanePseudo => Some(Pane::Pseudo),
                        A::PaneHex => Some(Pane::Hex),
                        A::PaneFunctions => Some(Pane::Functions),
                        A::PaneStrings => Some(Pane::Strings),
                        A::PaneStructs => Some(Pane::Structs),
                        A::PaneImports => Some(Pane::Imports),
                        A::PaneExports => Some(Pane::Exports),
                        A::PaneNames => Some(Pane::Names),
                        A::PaneSegments => Some(Pane::Segments),
                        A::PaneGraph => Some(Pane::GraphOverview),
                        A::PaneXrefs => Some(Pane::Xrefs),
                        A::PaneAi => Some(Pane::Ai),
                        A::PaneOutput => Some(Pane::Output),
                        _ => None,
                    };
                    if let Some(kind) = pane {
                        this.focus_pane(kind, window, cx);
                    } else {
                        match action {
                            A::ZoomIn => this.zoom_in(cx),
                            A::ZoomOut => this.zoom_out(cx),
                            A::ZoomReset => this.reset_zoom(cx),
                            A::ToggleTheme => this.toggle_theme(cx),
                            A::OpenShortcuts => this.open_shortcuts_window(window, cx),
                            _ => return,
                        }
                    }
                    cx.stop_propagation();
                }),
            )
            // File drag from the OS: gpui turns it into an `ExternalPaths` drag, so the
            // drop target and the hint come from the same root element.
            .on_drag_move::<gpui_kit::ExternalPaths>(cx.listener(
                |this, _event: &gpui_kit::DragMoveEvent<gpui_kit::ExternalPaths>, _window, cx| {
                    if !this.drop_hover {
                        this.drop_hover = true;
                        cx.notify();
                    }
                },
            ))
            .on_file_drop_exit(cx.listener(
                |this, _event: &gpui_kit::FileDropEvent, _window, cx| {
                    if this.drop_hover {
                        this.drop_hover = false;
                        cx.notify();
                    }
                },
            ))
            .on_drop::<gpui_kit::ExternalPaths>(cx.listener(
                |this, paths: &gpui_kit::ExternalPaths, window, cx| {
                    this.drop_hover = false;
                    match paths.paths().first().cloned() {
                        Some(path) => this.import_source(path, window, cx),
                        None => cx.notify(),
                    }
                },
            ))
            .child(self.menu_bar(cx))
            .child(band)
            .child(
                div()
                    .h(px(body_h))
                    .flex_none()
                    .min_h_0()
                    .overflow_hidden()
                    .child(self.area.clone()),
            )
            .child(self.status_bar(
                status,
                lang,
                self.workspace.read(cx).cursor_status(cx),
                self.workspace.read(cx).analysis_elapsed(),
                self.workspace.read(cx).analysis_notice().cloned(),
                self.workspace.read(cx).has_session(),
            ))
            .child(menu_dropdown)
            .children(self.about_open.then(|| self.about_card(cx)))
            .children(self.drop_hover.then(|| self.drop_overlay(lang)))
    }
}
impl Shell {
    /// Menu bar plus the 中/EN language toggle (the rest of the menus are still
    /// labels; the command palette carries the actions).
    /// The app icon, embedded once (egui's About shows the same 64×64 image).
    fn about_icon() -> std::sync::Arc<gpui_kit::Image> {
        static ICON: std::sync::OnceLock<std::sync::Arc<gpui_kit::Image>> =
            std::sync::OnceLock::new();
        ICON.get_or_init(|| {
            std::sync::Arc::new(gpui_kit::Image::from_bytes(
                gpui_kit::ImageFormat::Png,
                include_bytes!("../../../assets/recraft.png").to_vec(),
            ))
        })
        .clone()
    }

    /// 帮助 → 关于: icon, name, version, licence — the gpui counterpart of egui's About.
    fn about_card(&mut self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let lang = self.workspace.read(cx).lang;
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            // 0xRRGGBBAA: black at 45% so the card stays fully opaque.
            .bg(gpui_kit::rgba(0x00000073))
            // The modal owns the pointer too: no click or wheel may reach the
            // panes painted underneath the dim layer.
            .occlude()
            .child(
                div()
                    .id("about-card")
                    .test_support()
                    .track_focus(&self.about_focus)
                    .key_context("recraft-about")
                    // Swallow Tab/Shift+Tab in the dialog instead of letting
                    // Root's tab traversal carry focus to the panes below.
                    .on_action(cx.listener(|_, _: &AboutTrapTab, _, _| {}))
                    // The modal owns every key while it is open. Escape and
                    // Enter close it; anything else is swallowed so shell
                    // shortcuts (F2/F5/F9, zoom, …) cannot drive the panes.
                    .on_key_down(
                        cx.listener(|this, event: &gpui_kit::KeyDownEvent, window, cx| {
                            if matches!(event.keystroke.key.as_str(), "escape" | "enter") {
                                this.close_about(window, cx);
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .w(px(360.0))
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .rounded_md()
                    .bg(rgb(surface_1()))
                    .border_1()
                    .border_color(rgb(border()))
                    .text_color(rgb(text()))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .h(px(64.0))
                            .flex_none()
                            .child(
                                gpui_kit::img(gpui_kit::ImageSource::Image(Shell::about_icon()))
                                    .w(px(64.0))
                                    .h(px(64.0))
                                    .flex_none(),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(div().text_size(px(16.0)).child("ReCraft"))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(rgb(muted()))
                                            .child(format!("v{}", env!("CARGO_PKG_VERSION"))),
                                    ),
                            ),
                    )
                    .child(div().text_size(px(11.5)).text_color(rgb(muted())).child(
                        crate::i18n::pick(
                            lang,
                            "二进制逆向工作台 · AGPL-3.0-only · 用 Rust + gpui 构建",
                            "A binary reverse-engineering workbench · AGPL-3.0-only · Rust + gpui",
                        ),
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(px(11.5))
                            .child(div().text_color(rgb(muted())).child("GitHub"))
                            .child(
                                div()
                                    .id("about-github")
                                    .test_support()
                                    .px_1()
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .text_color(rgb(accent()))
                                    .whitespace_nowrap()
                                    .hover(|style| style.bg(rgb(crate::theme::surface_2())))
                                    .aria_label(env!("CARGO_PKG_REPOSITORY"))
                                    .child(env!("CARGO_PKG_REPOSITORY"))
                                    .on_click(|_event, _window, cx: &mut gpui_kit::App| {
                                        cx.open_url(env!("CARGO_PKG_REPOSITORY"));
                                    }),
                            ),
                    )
                    .child(
                        div().flex().justify_end().child(
                            div()
                                .id("about-close")
                                .test_support()
                                .px_3()
                                .py_1()
                                .rounded_sm()
                                .bg(rgb(accent()))
                                .text_color(rgb(surface_0()))
                                .cursor_pointer()
                                .child(crate::i18n::pick(lang, "关闭", "Close"))
                                .on_click(cx.listener(|this, _e, window, cx| {
                                    this.close_about(window, cx);
                                })),
                        ),
                    ),
            )
            .into_any_element()
    }

    /// Hint while a file drag from the OS hovers the window (egui's drop target overlay).
    fn drop_overlay(&self, lang: crate::i18n::Lang) -> gpui_kit::AnyElement {
        div()
            .id("drop-overlay")
            .test_support()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            // 0xRRGGBBAA: black at 35%, like egui's dimmed drop target.
            .bg(gpui_kit::rgba(0x00000059))
            .child(
                div()
                    .px_6()
                    .py_4()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(accent()))
                    .bg(rgb(surface_1()))
                    .text_size(px(14.0))
                    .text_color(rgb(text()))
                    .child(crate::i18n::pick(
                        lang,
                        "松开以打开工程或二进制",
                        "Release to open the project or binary",
                    )),
            )
            .into_any_element()
    }

    /// Left edge of the `index`-th menu title: the bar's `px_3` padding, the shaped titles
    /// and the `gap_5` between them, clamped so a 240 px dropdown stays inside the window.
    /// The dropdown used to assume a 64 px pitch that the flex row never had, so it drifted
    /// right of the title it belonged to (and out of a narrow window).
    fn menu_anchor_x(&self, window: &mut Window, lang: crate::i18n::Lang, index: usize) -> f32 {
        let scale = crate::metrics::scale();
        let bar_pad = MENU_BAR_PAD_X * scale;
        let dropdown_w = MENU_DROPDOWN_WIDTH * scale;
        let edge = MENU_DROPDOWN_EDGE * scale;
        let mut x = bar_pad;
        for (slot, label) in crate::i18n::menus(lang).iter().enumerate() {
            if slot == index {
                break;
            }
            x += menu_title_advance(menu_title_width(window, label), scale);
        }
        let limit = window.viewport_size().width.as_f32() - dropdown_w - edge;
        x.clamp(edge, limit.max(edge))
    }
    fn menu_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = self.workspace.read(cx).lang;
        let palette = crate::theme::palette();
        let hover_color = menu_hover_color(palette, true);
        let open_menu = self.open_menu;
        div()
            .id("menu-bar")
            .test_support()
            .flex_none()
            .h(px(34.0))
            .flex()
            .items_center()
            .gap(px(MENU_BAR_GAP))
            .px(px(MENU_BAR_PAD_X))
            .bg(rgb(surface_1()))
            .border_b_1()
            .border_color(rgb(border()))
            .text_size(px(13.0))
            .children(
                crate::i18n::menus(lang)
                    .into_iter()
                    .enumerate()
                    .map(|(index, label)| {
                        let open = open_menu == Some(index);
                        div()
                            .id(("menu", index))
                            .test_support()
                            .h(px(MENU_TITLE_HEIGHT))
                            .px(px(MENU_TITLE_PAD_X))
                            .flex()
                            .items_center()
                            .rounded_sm()
                            .cursor_pointer()
                            .text_color(rgb(text()))
                            .when(open, |item| item.bg(rgb(palette.surface_2)))
                            .when_some(hover_color, |item, color| {
                                item.hover(move |style| style.bg(rgb(color)))
                            })
                            .child(label)
                            .on_click(cx.listener(move |this, _e, _w, cx| {
                                this.open_menu = if this.open_menu == Some(index) {
                                    None
                                } else {
                                    Some(index)
                                };
                                this.submenu = None;
                                cx.notify();
                            }))
                    }),
            )
    }

    fn status_bar(
        &self,
        source: String,
        lang: crate::i18n::Lang,
        right: String,
        analysis: Option<std::time::Duration>,
        notice: Option<AnalysisNotice>,
        has_project: bool,
    ) -> impl IntoElement {
        let running = analysis.is_some();
        let analysis_label = if running {
            crate::i18n::pick(lang, "取消分析", "Cancel analysis")
        } else {
            crate::i18n::pick(lang, "重新分析", "Re-analyse")
        };
        let right_text = if right.is_empty() {
            format!("ReCraft {}", env!("CARGO_PKG_VERSION"))
        } else {
            right
        };
        let analysis_text = analysis_status_text(lang, analysis, notice.as_ref());
        let workspace = self.workspace.clone();
        div()
            .flex_none()
            .h(px(24.0))
            .flex()
            .items_center()
            .justify_between()
            .px_3()
            .bg(rgb(surface_1()))
            .border_t_1()
            .border_color(rgb(border()))
            .text_size(px(11.5))
            .text_color(rgb(muted()))
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(
                        div()
                            .id("analysis-indicator")
                            .test_support()
                            .aria_label(analysis_text.clone())
                            .text_color(rgb(accent()))
                            .child(analysis_text)
                            // IDA's analysis indicator has a right-click menu with
                            // `Reanalyze program`; the same slot cancels a running job.
                            .context_menu(move |menu, _window, _cx| {
                                let workspace = workspace.clone();
                                let item = PopupMenuItem::new(analysis_label)
                                    .disabled(!running && !has_project)
                                    .on_click(move |_event, _window, cx| {
                                        workspace.update(cx, |workspace, cx| {
                                            if running {
                                                workspace.cancel_analysis(cx);
                                            } else {
                                                workspace.start_analysis(cx);
                                            }
                                        });
                                    });
                                menu.item(item)
                            }),
                    )
                    .child(
                        div()
                            .id("status-source")
                            .test_support()
                            .aria_label(source.clone())
                            .child(source),
                    ),
            )
            .child(
                div()
                    .id("status-right")
                    .test_support()
                    .aria_label(right_text.clone())
                    .w(px(420.0))
                    .flex_none()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(right_text),
            )
    }
}

/// Status-bar text for the analysis slot. A live job shows its elapsed time;
/// after it finishes the last notice stays visible, so even a fast import that
/// ends before its first frame still leaves a visible result instead of `AU: idle`.
fn analysis_status_text(
    lang: crate::i18n::Lang,
    elapsed: Option<std::time::Duration>,
    notice: Option<&AnalysisNotice>,
) -> String {
    if let Some(elapsed) = elapsed {
        return format!(
            "{} {:.1}s",
            crate::i18n::pick(lang, "分析中…", "Analysing…"),
            elapsed.as_secs_f64()
        );
    }
    match notice {
        Some(AnalysisNotice::Done {
            functions,
            strings,
            elapsed_ms,
        }) => crate::i18n::pick_owned(
            lang,
            format!("分析完成：{functions} 个函数 / {strings} 条字符串（{elapsed_ms:.0} ms）"),
            format!(
                "Analysis done: {functions} functions / {strings} strings ({elapsed_ms:.0} ms)"
            ),
        ),
        Some(AnalysisNotice::Cancelled) => {
            crate::i18n::pick(lang, "分析已取消", "Analysis cancelled").to_owned()
        }
        Some(AnalysisNotice::Failed(error)) => crate::i18n::pick_owned(
            lang,
            format!("分析失败：{error}"),
            format!("Analysis failed: {error}"),
        ),
        // egui's status bar opens with IDA's analysis state.
        None => crate::i18n::pick(lang, "AU: 空闲", "AU: idle").to_owned(),
    }
}

/// The IDA-like default workspace, built from the pane entities the shell owns.
fn layout_from_panes(panes: &[(Pane, Entity<PaneView>)]) -> DockLayout {
    let pane = |kind: Pane| -> Entity<PaneView> {
        panes
            .iter()
            .find(|(other, _)| *other == kind)
            .map(|(_, entity)| entity.clone())
            .expect("every pane is created by Shell::new")
    };
    let main_tabs = DockLayout::tabs()
        .panel(pane(Pane::View))
        .panel(pane(Pane::Pseudo))
        .panel(pane(Pane::Xrefs))
        .panel(pane(Pane::Hex))
        .panel(pane(Pane::Strings))
        .panel(pane(Pane::Structs))
        .panel(pane(Pane::Imports))
        .panel(pane(Pane::Exports));
    let left = DockLayout::tabs().panel(pane(Pane::Functions));
    let center = DockLayout::v_split().child(main_tabs, None).child(
        DockLayout::tabs().panel(pane(Pane::Output)),
        Some(px(180.0)),
    );
    let right = DockLayout::tabs().panel(pane(Pane::Ai));
    DockLayout::h_split()
        .child(left, Some(px(380.0)))
        .child(center, None)
        .child(right, Some(px(420.0)))
}
/// One item in a menu-bar dropdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuAction {
    OpenProject,
    ImportFile,
    CloseProject,
    Recent,
    Undo,
    Redo,
    Rename,
    Comment,
    XrefsTo,
    XrefsFrom,
    Goto,
    Back,
    Forward,
    Filter(Pane),
    McpWindow,
    /// Options → AI 设置…: the provider / prompt settings window.
    AiSettings,
    /// Options → 快捷键…: the keyboard-shortcut settings window.
    Shortcuts,
    /// Options → 切换反编译后端（Kuna / 内置）.
    #[cfg(feature = "kuna")]
    KunaBackend,
    McpStart,
    McpStop,
    /// 选项 → 重新分析 / 取消分析 (the menu shows one of the two).
    Analyze,
    CancelAnalysis,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    Theme,
    /// Options → Language submenu entry.
    LanguageSubmenu,
    /// Pick one of the languages in the Options → Language submenu.
    SetLang(crate::i18n::Lang),
    Bytes,
    ResetLayout,
    ClosePane,
    /// Non-interactive divider between groups of menu entries.
    Separator,
    Focus(Pane),
    About,
}

/// Whether a menu-bar action is available in the current state.
///
/// IDA leaves `Reanalyze program` unavailable while no database is loaded, so
/// 「重新分析」 stays visible but disabled until a project is open. Cancelling a
/// running analysis is always available from the same slot.
pub fn menu_action_enabled(action: MenuAction, has_project: bool) -> bool {
    match action {
        MenuAction::Analyze => has_project,
        _ => true,
    }
}

/// Items of the `index`-th menu-bar dropdown (0 文件 … 8 帮助, see [`crate::i18n::menus`]).
pub fn menu_items(index: usize, lang: crate::i18n::Lang) -> Vec<(String, MenuAction)> {
    menu_items_with(index, lang, None)
}

/// Like [`menu_items`], but labels carry the currently configured keys.
pub fn menu_items_with(
    index: usize,
    lang: crate::i18n::Lang,
    shortcuts: Option<&crate::shortcuts::Shortcuts>,
) -> Vec<(String, MenuAction)> {
    let pick = crate::i18n::pick;
    let keyed = |zh: &'static str, en: &'static str, action: crate::shortcuts::ShortcutAction| {
        let base = pick(lang, zh, en);
        let binding = shortcuts
            .map(|shortcuts| shortcuts.binding(action))
            .unwrap_or_else(|| action.default_binding());
        match binding {
            Some(chord) => format!("{base}  {}", chord.display()),
            None => base.to_owned(),
        }
    };
    match index {
        0 => vec![
            (
                pick(lang, "打开工程…", "Open project…").to_owned(),
                MenuAction::OpenProject,
            ),
            (
                pick(lang, "打开文件…（exe/dll/elf）", "Open file… (exe/dll/elf)").to_owned(),
                MenuAction::ImportFile,
            ),
            (
                pick(lang, "关闭工程", "Close project").to_owned(),
                MenuAction::CloseProject,
            ),
            (
                pick(lang, "最近工程", "Recent projects").to_owned(),
                MenuAction::Recent,
            ),
        ],
        1 => vec![
            (
                keyed(
                    "撤销",
                    "Undo",
                    crate::shortcuts::ShortcutAction::ListingUndo,
                ),
                MenuAction::Undo,
            ),
            (
                keyed(
                    "重做",
                    "Redo",
                    crate::shortcuts::ShortcutAction::ListingRedo,
                ),
                MenuAction::Redo,
            ),
            (
                keyed(
                    "重命名…",
                    "Rename…",
                    crate::shortcuts::ShortcutAction::Rename,
                ),
                MenuAction::Rename,
            ),
            (
                keyed(
                    "注释…",
                    "Comment…",
                    crate::shortcuts::ShortcutAction::ListingComment,
                ),
                MenuAction::Comment,
            ),
        ],
        2 => vec![
            (
                keyed(
                    "跳转到地址…",
                    "Jump to address…",
                    crate::shortcuts::ShortcutAction::ListingGoto,
                ),
                MenuAction::Goto,
            ),
            (
                keyed(
                    "交叉引用",
                    "Xrefs to",
                    crate::shortcuts::ShortcutAction::XrefsTo,
                ),
                MenuAction::XrefsTo,
            ),
            (
                keyed(
                    "引用出去",
                    "Xrefs from",
                    crate::shortcuts::ShortcutAction::XrefsFrom,
                ),
                MenuAction::XrefsFrom,
            ),
            (
                keyed(
                    "后退",
                    "Back",
                    crate::shortcuts::ShortcutAction::ListingBack,
                ),
                MenuAction::Back,
            ),
            (
                keyed(
                    "前进",
                    "Forward",
                    crate::shortcuts::ShortcutAction::ListingForward,
                ),
                MenuAction::Forward,
            ),
        ],
        3 => vec![
            (
                pick(lang, "搜索函数", "Search functions").to_owned(),
                MenuAction::Filter(Pane::Functions),
            ),
            (
                pick(lang, "搜索字符串", "Search strings").to_owned(),
                MenuAction::Filter(Pane::Strings),
            ),
            (
                pick(lang, "搜索名称", "Search names").to_owned(),
                MenuAction::Filter(Pane::Names),
            ),
        ],
        7 => vec![
            (
                pick(lang, "MCP 服务器…", "MCP server…").to_owned(),
                MenuAction::McpWindow,
            ),
            (
                pick(lang, "启动 MCP 服务器", "Start MCP server").to_owned(),
                MenuAction::McpStart,
            ),
            (
                pick(lang, "停止 MCP 服务器", "Stop MCP server").to_owned(),
                MenuAction::McpStop,
            ),
        ],
        8 => vec![(
            pick(lang, "关于 ReCraft", "About ReCraft").to_owned(),
            MenuAction::About,
        )],
        4 => {
            let mut panes: Vec<Pane> = Pane::all().to_vec();
            panes.push(Pane::Ai);
            let mut items: Vec<(String, MenuAction)> = panes
                .into_iter()
                .map(|kind| (kind.title(lang).to_owned(), MenuAction::Focus(kind)))
                .collect();
            items.push((
                keyed("放大", "Zoom in", crate::shortcuts::ShortcutAction::ZoomIn),
                MenuAction::ZoomIn,
            ));
            items.push((
                keyed(
                    "缩小",
                    "Zoom out",
                    crate::shortcuts::ShortcutAction::ZoomOut,
                ),
                MenuAction::ZoomOut,
            ));
            items.push((
                keyed(
                    "重置缩放",
                    "Reset zoom",
                    crate::shortcuts::ShortcutAction::ZoomReset,
                ),
                MenuAction::ZoomReset,
            ));
            items
        }
        5 => {
            let items = vec![
                (
                    keyed(
                        "浅色 / 深色",
                        "Light / dark",
                        crate::shortcuts::ShortcutAction::ToggleTheme,
                    ),
                    MenuAction::Theme,
                ),
                (
                    pick(lang, "AI 设置…", "AI settings…").to_owned(),
                    MenuAction::AiSettings,
                ),
                (
                    keyed(
                        "快捷键…",
                        "Keyboard shortcuts…",
                        crate::shortcuts::ShortcutAction::OpenShortcuts,
                    ),
                    MenuAction::Shortcuts,
                ),
                (
                    pick(lang, "语言", "Language").to_owned(),
                    MenuAction::LanguageSubmenu,
                ),
                (
                    pick(lang, "显示 / 隐藏字节列", "Show / hide bytes").to_owned(),
                    MenuAction::Bytes,
                ),
            ];
            #[cfg(feature = "kuna")]
            let items = {
                let mut items = items;
                items.push((
                    pick(
                        lang,
                        "切换反编译后端（Kuna / 内置）",
                        "Switch decompiler backend (Kuna / built-in)",
                    )
                    .to_owned(),
                    MenuAction::KunaBackend,
                ));
                items
            };
            items
        }
        6 => vec![
            (
                pick(lang, "重置布局", "Reset layout").to_owned(),
                MenuAction::ResetLayout,
            ),
            (
                pick(lang, "关闭当前面板", "Close current panel").to_owned(),
                MenuAction::ClosePane,
            ),
        ],
        _ => Vec::new(),
    }
}

/// The 窗口 dropdown: the windows that are open right now (from the live dock
/// tree), a divider when there are any, then the fixed layout commands. What
/// can be opened belongs to 视图; this menu is not a second copy of that list.
fn window_menu_items(open: &[Pane], lang: crate::i18n::Lang) -> Vec<(String, MenuAction)> {
    let mut items: Vec<(String, MenuAction)> = open
        .iter()
        .map(|kind| (kind.title(lang).to_owned(), MenuAction::Focus(*kind)))
        .collect();
    if !items.is_empty() {
        items.push((String::new(), MenuAction::Separator));
    }
    items.extend(menu_items(6, lang));
    items
}

/// The second-level entries of Options → Language. The names are shown in
/// their own language so a user can always find their preferred one.
pub fn language_menu_items() -> Vec<(String, MenuAction)> {
    vec![
        (
            "中文".to_owned(),
            MenuAction::SetLang(crate::i18n::Lang::Zh),
        ),
        (
            "English".to_owned(),
            MenuAction::SetLang(crate::i18n::Lang::En),
        ),
    ]
}

/// One legend entry: a coloured square and its label.
fn legend_item(color: u32, label: &'static str) -> gpui_kit::AnyElement {
    div()
        .flex()
        .items_center()
        .gap_1()
        .child(div().w(px(8.0)).h(px(8.0)).rounded_sm().bg(rgb(color)))
        .child(div().child(label))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::base::Root;
    use gpui_kit::test::{TestQueryExt as _, TestWindowExt};
    use gpui_kit::{Bounds, TestAppContext, WindowBounds, WindowHandle, WindowOptions, size};

    fn open_shell_with(
        cx: &mut TestAppContext,
        initial: Option<std::path::PathBuf>,
    ) -> (WindowHandle<Root>, Entity<Shell>) {
        cx.update(|cx| {
            let bounds = Bounds {
                origin: Default::default(),
                size: size(px(1400.0), px(900.0)),
            };
            let (window, content) = gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| Shell::new_with(window, cx, initial.clone())),
            )
            .expect("open shell window");
            (window.downcast::<Root>().expect("Root"), content)
        })
    }

    fn make_test_project(tag: &str) -> std::path::PathBuf {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/x64/corpus.exe");
        let bytes = std::fs::read(&fixture).expect("fixture binary");
        let project = std::env::temp_dir().join(format!(
            "recraft-recent-{tag}-{}.rcraft",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&project);
        recraft_core::Session::create(&project, &bytes, &mut |_, _| {}, &|| false)
            .expect("create project from binary");
        project
    }

    /// An analysed copy of the CI-built corpus.exe for tests that need real rows.
    fn make_analyzed_test_project(tag: &str) -> std::path::PathBuf {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/x64/corpus.exe");
        let bytes =
            std::fs::read(&fixture).expect("corpus.exe fixture (run corpus/build.ps1 first)");
        let project = std::env::temp_dir().join(format!(
            "recraft-analyzed-{tag}-{}.rcraft",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&project);
        let mut session =
            recraft_core::Session::create(&project, &bytes, &mut |_, _| {}, &|| false)
                .expect("create project from binary");
        let result = recraft_analysis::analyze(&mut session).expect("analyze corpus fixture");
        recraft_analysis::persist(&mut session, &result).expect("persist analysis");
        project
    }

    #[test]
    fn import_lands_next_to_the_binary_and_leaves_projects_alone() {
        let exe = std::path::Path::new("C:/samples/hello.exe");
        assert_eq!(
            Shell::import_project_path(exe),
            Some(std::path::PathBuf::from("C:/samples/hello.rcraft"))
        );
        let project = std::path::Path::new("C:/samples/hello.rcraft");
        assert_eq!(Shell::import_project_path(project), None);
        let upper = std::path::Path::new("C:/samples/HELLO.RCRAFT");
        assert_eq!(Shell::import_project_path(upper), None);
    }

    /// A `.rcraft` dropped from the OS opens, and the drag hint is drawn while it hovers.
    #[gpui_kit::test]
    fn dropping_a_project_opens_it_and_shows_the_hint(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/x64/corpus.exe");
        let bytes = std::fs::read(&fixture).expect("fixture binary");
        let project =
            std::env::temp_dir().join(format!("recraft-drop-{}.rcraft", std::process::id()));
        let _ = std::fs::remove_file(&project);
        recraft_core::Session::create(&project, &bytes, &mut |_, _| {}, &|| false)
            .expect("create project from binary");
        let (handle, shell) = open_shell(cx);
        cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
            .unwrap();
        let position = gpui_kit::point(px(300.0), px(300.0));
        let paths = gpui_kit::ExternalPaths(smallvec::smallvec![project.clone()]);
        cx.update_window(handle.into(), |_, window, cx| {
            window.dispatch_event(
                gpui_kit::PlatformInput::FileDrop(gpui_kit::FileDropEvent::Entered {
                    position,
                    paths,
                }),
                cx,
            );
            window.render_frame(cx);
            assert!(
                window.try_find("drop-overlay").is_some(),
                "the drag hint should be drawn while the file hovers"
            );
            window.dispatch_event(
                gpui_kit::PlatformInput::FileDrop(gpui_kit::FileDropEvent::Submit { position }),
                cx,
            );
        })
        .unwrap();
        cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert!(
            cx.update(|cx| shell.read(cx).workspace.read(cx).has_session()),
            "the dropped project should be open"
        );
        assert!(
            !cx.update(|cx| shell.read(cx).drop_hover),
            "the hint clears once the drop lands"
        );
        let _ = std::fs::remove_file(&project);
    }

    #[gpui_kit::test]
    fn importing_a_binary_creates_a_project_that_opens(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/x64/corpus.exe");
        let bytes = std::fs::read(&fixture).expect("fixture binary");
        let target =
            std::env::temp_dir().join(format!("recraft-import-{}.rcraft", std::process::id()));
        let _ = std::fs::remove_file(&target);
        recraft_core::Session::create(&target, &bytes, &mut |_, _| {}, &|| false)
            .expect("create project from binary");
        assert!(target.exists(), "the project file is written");
        let workspace = cx.new(|cx| crate::workspace::Workspace::open(&target, cx));
        assert!(
            cx.update(|cx| workspace.read(cx).disasm.read(cx).len()) > 0,
            "the imported project has a listing"
        );
        let _ = std::fs::remove_file(&target);
    }

    /// Pump the import's async task and the analysis worker until the function list
    /// has been rebuilt. The import creates the project on the background executor and
    /// only then hands it to the foreground task that opens it and starts analysis.
    fn finish_import_and_analysis(
        cx: &mut TestAppContext,
        handle: WindowHandle<Root>,
        shell: &Entity<Shell>,
    ) {
        cx.run_until_parked();
        assert!(
            cx.update(|cx| shell.read(cx).workspace.read(cx).has_session()),
            "the imported project should open"
        );
        assert!(
            cx.update(|cx| shell.read(cx).workspace.read(cx).analysis_running()),
            "importing a binary must start analysis without a menu click"
        );
        wait_for_analysis(cx, handle, shell);
    }

    /// Drive the window like the platform does: each render's animation-frame request
    /// is delivered before the next render. This catches a missing follow-up frame
    /// after completion, which a second manual `render_frame` would hide.
    fn wait_for_analysis(
        cx: &mut TestAppContext,
        handle: WindowHandle<Root>,
        shell: &Entity<Shell>,
    ) {
        for _ in 0..500 {
            let (running, follow_up) = cx
                .update_window(handle.into(), |_, window, cx| {
                    window.render_frame(cx);
                    let running = shell.read(cx).workspace.read(cx).analysis_running();
                    // GPUI tests have no platform frame loop; deliver what this
                    // render requested the same way the real window does.
                    let follow_up = window.simulate_next_frame(cx);
                    (running, follow_up)
                })
                .expect("render the shell while analysis runs");
            assert!(
                follow_up > 0,
                "an analysis frame must request the next frame (running={running})"
            );
            if !running {
                // The completion frame updated the workspace; the follow-up frame
                // it requested is what repaints the Functions pane from that state.
                cx.update_window(handle.into(), |_, window, cx| {
                    window.render_frame(cx);
                    assert!(
                        window.try_find("functions-analysing").is_none(),
                        "the follow-up frame after completion must repaint the Functions pane"
                    );
                })
                .expect("render the rebuilt function list");
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("the analysis should finish within 10 seconds");
    }

    /// The agent runs on its own thread and its events arrive while the UI is idle.
    /// `poll_ai` drains the channel during a draw, where `cx.notify` alone cannot
    /// schedule another frame; while a question is in flight each painted frame must
    /// therefore schedule the next one, or streamed text only appears when the user
    /// moves the mouse or types.
    #[gpui_kit::test]
    fn ai_streaming_requests_follow_up_frames(cx: &mut TestAppContext) {
        use crate::workspace::{AiEvent, AiMessage, AiRole, AiStatus};

        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        let workspace = cx.update(|cx| shell.read(cx).workspace.clone());
        // Use the window once first, so Shell's cached view exists when the
        // question starts (the real app has been open for a while at that point).
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
        })
        .expect("render the idle shell");
        let mut settle = usize::MAX;
        for _ in 0..8 {
            settle = cx
                .update_window(handle.into(), |_, window, cx| {
                    window.draw(cx).clear(cx);
                    window.simulate_next_frame(cx)
                })
                .expect("settle the idle shell");
            if settle == 0 {
                break;
            }
        }
        assert_eq!(settle, 0, "the idle shell should settle before the test");

        let (tx, rx) = std::sync::mpsc::channel::<AiEvent>();
        cx.update(|cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.ai.messages.push(AiMessage {
                    role: AiRole::User,
                    text: "你好".to_owned(),
                    open: false,
                });
                workspace.ai.events = Some(rx);
                workspace.ai.busy = true;
                workspace.ai.status = AiStatus::Thinking;
                cx.notify();
            });
        });

        // Draw the scheduled frames directly instead of using the test helper
        // `render_frame`, which calls `window.refresh()` and would hide whether the
        // previous frame really woke the view for another pass. Only the workspace was
        // notified above, the same way `ai_ask` does it.
        tx.send(AiEvent::TurnStart).expect("queue turn start");
        tx.send(AiEvent::Delta("你好".to_owned()))
            .expect("queue first delta");

        // First frame: the first streamed chunk lands in the transcript and a
        // follow-up frame is requested.
        let (first_text, follow_up) = cx
            .update_window(handle.into(), |_, window, cx| {
                window.draw(cx).clear(cx);
                let workspace = workspace.read(cx);
                let text = workspace
                    .ai
                    .messages
                    .last()
                    .map(|message| message.text.clone())
                    .unwrap_or_default();
                (text, window.simulate_next_frame(cx))
            })
            .expect("render the first streamed delta");
        assert_eq!(first_text, "你好");
        assert!(
            follow_up > 0,
            "a frame rendered while the assistant is busy must request another one"
        );

        // A frame can also run before the next token arrives. It has nothing to
        // drain yet, but must still keep the chain alive while the question is busy.
        let follow_up = cx
            .update_window(handle.into(), |_, window, cx| {
                window.draw(cx).clear(cx);
                window.simulate_next_frame(cx)
            })
            .expect("render a frame while waiting for the next delta");
        assert!(
            follow_up > 0,
            "an idle frame between streamed deltas must keep polling while busy"
        );

        // The next delta arrives between frames. Rendering on the platform's
        // scheduled follow-up frame must show it without any user input.
        tx.send(AiEvent::Delta("，世界".to_owned()))
            .expect("queue second delta");
        let (second_text, follow_up) = cx
            .update_window(handle.into(), |_, window, cx| {
                window.draw(cx).clear(cx);
                let workspace = workspace.read(cx);
                let text = workspace
                    .ai
                    .messages
                    .last()
                    .map(|message| message.text.clone())
                    .unwrap_or_default();
                (text, window.simulate_next_frame(cx))
            })
            .expect("render the second streamed delta");
        assert_eq!(second_text, "你好，世界");
        assert!(
            follow_up > 0,
            "the final answer has not arrived yet, so keep requesting frames"
        );

        // The final snapshot replaces the streamed bubble and ends the run: there is
        // no longer any reason to keep drawing without new input.
        tx.send(AiEvent::Answer("你好，世界！".to_owned()))
            .expect("queue final answer");
        let (final_text, busy) = cx
            .update_window(handle.into(), |_, window, cx| {
                window.draw(cx).clear(cx);
                let workspace = workspace.read(cx);
                let text = workspace
                    .ai
                    .messages
                    .last()
                    .map(|message| message.text.clone())
                    .unwrap_or_default();
                let busy = workspace.ai.busy;
                (text, busy)
            })
            .expect("render the final answer");
        assert_eq!(final_text, "你好，世界！");
        assert!(!busy, "the final answer ends the in-flight question");

        // A layout-affecting final frame may legitimately schedule one settling
        // frame; after that, no further frames are requested.
        let mut settled = false;
        for _ in 0..3 {
            let follow_up = cx
                .update_window(handle.into(), |_, window, cx| {
                    window.draw(cx).clear(cx);
                    window.simulate_next_frame(cx)
                })
                .expect("settle the finished transcript");
            if follow_up == 0 {
                settled = true;
                break;
            }
        }
        assert!(settled, "frames stop once the assistant has answered");
    }

    /// IDA's auto-analysis: importing a binary fills the Functions pane on its own.
    #[gpui_kit::test]
    fn importing_a_binary_starts_analysis(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/x64/corpus.exe");
        let source =
            std::env::temp_dir().join(format!("recraft-import-auto-{}.exe", std::process::id()));
        let project = source.with_extension("rcraft");
        let _ = std::fs::remove_file(&source);
        let _ = std::fs::remove_file(&project);
        std::fs::copy(&fixture, &source).expect("copy fixture binary");
        let (handle, shell) = open_shell(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.import_source(source.clone(), window, cx);
            });
        })
        .unwrap();
        finish_import_and_analysis(cx, handle, &shell);
        let (functions, log) = cx.update(|cx| {
            let workspace = shell.read(cx).workspace.read(cx);
            (
                workspace.functions.len(),
                workspace.log_rows(crate::i18n::Lang::Zh),
            )
        });
        assert!(
            functions > 0,
            "the Functions pane should have rows after the import's analysis"
        );
        assert!(
            log.iter().any(|(_, line)| line.contains("分析完成")),
            "the auto-analysis completion is logged: {log:?}"
        );
        assert!(
            log.iter().any(|(_, line)| line.contains("自动分析…")),
            "the import's first pass is logged as automatic: {log:?}"
        );
        assert!(
            !log.iter().any(|(_, line)| line.contains("重新分析…")),
            "a fresh import must not be logged as a manual re-run: {log:?}"
        );
        let (label, notice) = cx
            .update_window(handle.into(), |_, window, cx| {
                window.render_frame(cx);
                assert!(
                    window.try_find("functions-analysing").is_none(),
                    "the analysing placeholder is replaced by the function list"
                );
                (
                    window
                        .find("analysis-indicator")
                        .label()
                        .unwrap_or_default()
                        .to_owned(),
                    shell.read(cx).workspace.read(cx).analysis_notice().cloned(),
                )
            })
            .unwrap();
        assert!(
            label.starts_with("分析完成：") && label.contains("个函数"),
            "the status bar keeps the completion notice: {label:?}"
        );
        assert!(
            matches!(
                &notice,
                Some(AnalysisNotice::Done { functions: done, .. }) if *done == functions
            ),
            "the workspace keeps the finished pass's summary: {notice:?}"
        );
        // The Shell must follow the workspace `load_project` swapped in, not only
        // the one it was built with: a second pass must reach the status-bar state.
        cx.update(|cx| {
            shell.update(cx, |shell, cx| {
                shell
                    .workspace
                    .update(cx, |workspace, cx| workspace.start_analysis(cx));
            });
        });
        cx.run_until_parked();
        assert!(
            cx.update(|cx| {
                let shell = shell.read(cx);
                shell.last_analysis_running && shell.last_analysis_notice.is_none()
            }),
            "Shell must observe the workspace that load_project installed"
        );
        wait_for_analysis(cx, handle, &shell);
        let _ = std::fs::remove_file(&source);
        let _ = std::fs::remove_file(&project);
    }

    #[test]
    fn analysis_status_keeps_progress_and_completion_feedback() {
        use crate::i18n::Lang;
        use std::time::Duration;
        assert_eq!(
            analysis_status_text(Lang::Zh, Some(Duration::from_millis(120)), None),
            "分析中… 0.1s"
        );
        let done = AnalysisNotice::Done {
            functions: 495,
            strings: 624,
            elapsed_ms: 59.6,
        };
        assert_eq!(
            analysis_status_text(Lang::Zh, None, Some(&done)),
            "分析完成：495 个函数 / 624 条字符串（60 ms）"
        );
        assert_eq!(
            analysis_status_text(Lang::En, None, Some(&done)),
            "Analysis done: 495 functions / 624 strings (60 ms)"
        );
        assert_eq!(analysis_status_text(Lang::Zh, None, None), "AU: 空闲");
        assert_eq!(
            analysis_status_text(Lang::Zh, None, Some(&AnalysisNotice::Cancelled)),
            "分析已取消"
        );
        assert_eq!(
            analysis_status_text(
                Lang::Zh,
                None,
                Some(&AnalysisNotice::Failed("disk full".to_owned()))
            ),
            "分析失败：disk full"
        );
    }

    /// A sibling project left behind by an import from before auto-analysis has no
    /// functions. Picking its binary again must fill it instead of reopening the stale
    /// empty project forever.
    #[gpui_kit::test]
    fn reopening_a_binary_fills_its_unanalysed_sibling_project(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/x64/corpus.exe");
        let bytes = std::fs::read(&fixture).expect("fixture binary");
        let source =
            std::env::temp_dir().join(format!("recraft-import-stale-{}.exe", std::process::id()));
        let project = source.with_extension("rcraft");
        let _ = std::fs::remove_file(&source);
        let _ = std::fs::remove_file(&project);
        std::fs::write(&source, &bytes).expect("write fixture binary");
        // What the old GUI import produced: an image in a project, but no analysis.
        recraft_core::Session::create(&project, &bytes, &mut |_, _| {}, &|| false)
            .expect("create project from binary");
        let stale = recraft_core::Session::open(&project).expect("open stale project");
        assert!(
            stale.functions().expect("read functions").is_empty(),
            "the stale project starts without function data"
        );
        drop(stale);
        let (handle, shell) = open_shell(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.import_source(source.clone(), window, cx);
            });
        })
        .unwrap();
        finish_import_and_analysis(cx, handle, &shell);
        let functions = cx.update(|cx| shell.read(cx).workspace.read(cx).functions.len());
        assert!(
            functions > 0,
            "re-picking the binary should analyse its empty sibling project"
        );
        let _ = std::fs::remove_file(&source);
        let _ = std::fs::remove_file(&project);
    }

    /// Open a shell through the command-line dispatch (without touching the real
    /// process arguments), the way `Shell::new` handles `argv[1]`.
    fn open_shell_dispatching(
        cx: &mut TestAppContext,
        initial: Option<std::path::PathBuf>,
    ) -> (WindowHandle<Root>, Entity<Shell>) {
        cx.update(|cx| {
            let bounds = Bounds {
                origin: Default::default(),
                size: size(px(1400.0), px(900.0)),
            };
            let (window, content) = gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| Shell::with_initial(window, cx, initial.clone())),
            )
            .expect("open shell window");
            (window.downcast::<Root>().expect("Root"), content)
        })
    }

    /// Dragging an exe onto an IDA shortcut passes it as the first argument; the
    /// shell must import and analyse it instead of trying to open it as a project.
    #[gpui_kit::test]
    fn startup_argument_imports_and_analyses_an_executable(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/x64/corpus.exe");
        let source =
            std::env::temp_dir().join(format!("recraft-startup-{}.exe", std::process::id()));
        let project = source.with_extension("rcraft");
        let _ = std::fs::remove_file(&source);
        let _ = std::fs::remove_file(&project);
        std::fs::copy(&fixture, &source).expect("copy fixture binary");
        let (handle, shell) = open_shell_dispatching(cx, Some(source.clone()));
        finish_import_and_analysis(cx, handle, &shell);
        let (opened, functions, log) = cx.update(|cx| {
            let workspace = shell.read(cx).workspace.read(cx);
            (
                workspace.last_project.clone(),
                workspace.functions.len(),
                workspace.log_rows(crate::i18n::Lang::Zh),
            )
        });
        assert_eq!(
            opened.as_deref(),
            Some(project.display().to_string().as_str())
        );
        assert!(functions > 0, "the imported executable should be analysed");
        assert!(
            log.iter().any(|(_, line)| line.contains("导入")),
            "the import is logged: {log:?}"
        );
        let _ = std::fs::remove_file(&source);
        let _ = std::fs::remove_file(&project);
        let _ = std::fs::remove_file(project.with_extension("rcraft-wal"));
        let _ = std::fs::remove_file(project.with_extension("rcraft-shm"));
    }

    /// A project records the hash of the bytes it was imported from; only a
    /// different source triggers the re-import question.
    #[test]
    fn source_differs_compares_the_recorded_image_hash() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/x64/corpus.exe");
        let bytes = std::fs::read(&fixture).expect("fixture binary");
        let project = std::env::temp_dir().join(format!(
            "recraft-source-differs-{}.rcraft",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&project);
        recraft_core::Session::create(&project, &bytes, &mut |_, _| {}, &|| false)
            .expect("create project from binary");
        assert!(
            !Shell::source_differs(&project, &bytes),
            "the same bytes match the recorded hash"
        );
        let mut rebuilt = bytes.clone();
        rebuilt.push(0);
        assert!(
            Shell::source_differs(&project, &rebuilt),
            "different bytes must not reuse the old analysis silently"
        );
        assert!(
            Shell::source_differs(
                std::path::Path::new("recraft-no-such-project.rcraft"),
                &bytes
            ),
            "an unverifiable project counts as different"
        );
        Shell::remove_project_files(&project);
        assert!(!project.exists(), "re-import removes the old project first");
        let _ = std::fs::remove_file(project.with_extension("rcraft-wal"));
        let _ = std::fs::remove_file(project.with_extension("rcraft-shm"));
    }

    fn open_shell(cx: &mut TestAppContext) -> (WindowHandle<Root>, Entity<Shell>) {
        cx.update(|cx| {
            let bounds = Bounds {
                origin: Default::default(),
                size: size(px(1400.0), px(900.0)),
            };
            let (window, content) = gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| Shell::new_with(window, cx, None)),
            )
            .expect("open shell window");
            (window.downcast::<Root>().expect("Root"), content)
        })
    }

    /// Every pane name shows up in the dumped dock tree (default and after a reset).
    fn dumped_names(shell: &Entity<Shell>, cx: &mut TestAppContext) -> String {
        let state = cx.update(|cx| shell.read(cx).area.read(cx).dump(cx));
        serde_json::to_string(&state).expect("dock state json")
    }

    #[gpui_kit::test]
    fn status_bar_mirrors_the_listing_cursor(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/x64/corpus.exe");
        let bytes = std::fs::read(&fixture).expect("fixture binary");
        let project =
            std::env::temp_dir().join(format!("recraft-status-{}.rcraft", std::process::id()));
        let _ = std::fs::remove_file(&project);
        recraft_core::Session::create(&project, &bytes, &mut |_, _| {}, &|| false)
            .expect("create project from binary");
        let (handle, shell) = open_shell_with(cx, Some(project.clone()));
        cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
            .unwrap();
        let first = cx.update(|cx| shell.read(cx).workspace.read(cx).cursor_status(cx));
        assert!(
            first.contains("0000"),
            "the cursor address should show: {first:?}"
        );
        assert!(
            first.contains(": "),
            "the row should carry the instruction too: {first:?}"
        );
        // Moving the listing cursor repaints with a different row.
        cx.update(|cx| {
            shell.update(cx, |shell, cx| {
                let disasm = shell.workspace.read(cx).disasm.clone();
                disasm.update(cx, |view, cx| {
                    assert!(view.len() > 2, "the fixture listing needs a few rows");
                    view.select(2, false);
                    cx.notify();
                });
            })
        });
        cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
            .unwrap();
        let second = cx.update(|cx| shell.read(cx).workspace.read(cx).cursor_status(cx));
        assert_ne!(first, second, "the status should follow the cursor");
        let _ = std::fs::remove_file(&project);
    }

    /// With no project the status bar says so: no leftover "示例数据" label and no
    /// made-up cursor row, just the no-project label and the app version.
    #[gpui_kit::test]
    fn status_bar_says_no_project_without_a_fake_cursor(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        let version = format!("ReCraft {}", env!("CARGO_PKG_VERSION"));
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find("status-source").label(), Some("未打开工程"));
            assert_eq!(
                window.find("status-right").label(),
                Some(version.as_str()),
                "the right status slot falls back to the version"
            );

            // The no-project label is computed while rendering, so a language switch
            // needs no stored-status rewrite.
            shell.update(cx, |shell, cx| {
                shell.workspace.update(cx, |workspace, cx| {
                    workspace.lang = crate::i18n::Lang::En;
                    workspace.lang_cell.store(
                        crate::i18n::Lang::En.code_u8(),
                        std::sync::atomic::Ordering::Relaxed,
                    );
                    cx.notify();
                });
            });
            window.render_frame(cx);
            assert_eq!(
                window.find("status-source").label(),
                Some("No project open")
            );
            assert_eq!(
                window.find("status-right").label(),
                Some(version.as_str()),
                "the right slot stays on the version, not a fake cursor row"
            );
        })
        .unwrap();
    }

    /// `Ctrl+=` / `Ctrl+-` / `Ctrl+0` scale the whole shell (ADR-017 D3).
    #[gpui_kit::test]
    fn zoom_shortcuts_scale_the_shell(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        let focus = cx.update(|cx| shell.read(cx).focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            let baseline = window.find("menu-bar").bounds().size.height;
            window.press("ctrl-=", cx);
            window.render_frame(cx);
            assert!(
                (shell.read(cx).zoom - 1.1).abs() < 0.001,
                "Ctrl+= steps the scale"
            );
            let zoomed = window.find("menu-bar").bounds().size.height;
            assert!(
                zoomed > baseline + gpui_kit::px(3.0),
                "the menu bar must grow with the scale: {baseline:?} -> {zoomed:?}"
            );
            window.press("ctrl--", cx);
            window.press("ctrl-0", cx);
            window.render_frame(cx);
            assert!(
                (shell.read(cx).zoom - 1.0).abs() < 0.001,
                "Ctrl+0 resets the scale"
            );
        })
        .unwrap();
    }

    /// The zoom entries live in the View menu (egui keeps them there too).
    #[test]
    fn view_menu_offers_zoom_controls() {
        let items = menu_items(4, crate::i18n::Lang::Zh);
        for action in [
            MenuAction::ZoomIn,
            MenuAction::ZoomOut,
            MenuAction::ZoomReset,
        ] {
            assert!(
                items.iter().any(|(_, item)| *item == action),
                "the View menu should offer {action:?}"
            );
        }
    }

    #[test]
    fn list_count_reports_shown_and_total() {
        assert_eq!(
            crate::panes::show_count(crate::i18n::Lang::Zh, 506, 506),
            "共 506 条"
        );
        assert_eq!(
            crate::panes::show_count(crate::i18n::Lang::Zh, 3, 506),
            "3 / 506 条"
        );
        assert_eq!(
            crate::panes::show_count(crate::i18n::Lang::Zh, 0, 0),
            "共 0 条"
        );
    }
    #[gpui_kit::test]
    fn tabs_draw_a_close_button(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (_shell, vcx) = cx.add_window_view(|window, cx| Shell::new_with(window, cx, None));
        vcx.run_until_parked();
        vcx.update(|window, cx| window.render_frame(cx));
        let bounds = vcx.debug_bounds("dock-tab-close-button");
        let viewport = vcx.update(|window, _cx| window.viewport_size());
        println!("viewport: {viewport:?} close button: {bounds:?}");
        assert!(bounds.is_some(), "closable tabs should draw a close button");
    }
    #[gpui_kit::test]
    fn clicking_a_function_row_jumps_to_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let fixture = make_analyzed_test_project("rows");
        let (handle, shell) = open_shell_with(cx, Some(fixture));
        cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
            .unwrap();
        let target = cx.update(|cx| {
            let shell = shell.read(cx);
            let workspace = shell.workspace.read(cx);
            (5usize, workspace.functions.get(5).map(|row| row.0))
        });
        assert!(target.1.is_some(), "the fixture has at least six functions");
        cx.update_window(handle.into(), |_, window, cx| {
            window.click(("function-row", target.0), cx);
            window.render_frame(cx);
        })
        .unwrap();
        let (cursor, jumped) = cx.update(|cx| {
            let shell = shell.read(cx);
            let workspace = shell.workspace.read(cx);
            (
                workspace.function_cursor,
                workspace.disasm.read(cx).cursor_row_text(),
            )
        });
        assert_eq!(cursor, 5, "the row becomes the cursor row");
        assert!(
            !jumped.is_empty(),
            "the listing moved to the clicked function: {jumped}"
        );
    }
    #[gpui_kit::test]
    fn focusing_a_pane_changes_the_active_tab(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        let before = dumped_names(&shell, cx);
        cx.update_window(handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| shell.focus_pane(Pane::Hex, window, cx));
            window.render_frame(cx);
        })
        .unwrap();
        let after = dumped_names(&shell, cx);
        assert_ne!(before, after, "select_panel should change the active tab");
    }

    #[gpui_kit::test]
    fn closing_a_pane_removes_it_and_focus_brings_it_back(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        let before = dumped_names(&shell, cx);
        assert!(before.contains("字符串"), "strings pane docked at start");
        cx.update_window(handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| shell.close_pane(Pane::Strings, window, cx));
            window.render_frame(cx);
        })
        .unwrap();
        let closed = dumped_names(&shell, cx);
        assert!(!closed.contains("字符串"), "close should drop the tab");
        cx.update_window(handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| shell.focus_pane(Pane::Strings, window, cx));
            window.render_frame(cx);
        })
        .unwrap();
        let reopened = dumped_names(&shell, cx);
        assert!(reopened.contains("字符串"), "focus should re-add the pane");
    }

    /// Closing a dock tab with its own × removes the panel inside the dock, not
    /// through `Shell::close_pane`. The View menu must still see that it is absent and
    /// re-add it; tracking only shell-initiated closes left the menu entry inert.
    #[gpui_kit::test]
    fn view_menu_reopens_a_pane_closed_from_the_dock(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        let lang = crate::i18n::Lang::Zh;
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let target = shell
                .read(cx)
                .panes
                .iter()
                .find(|(kind, _)| *kind == Pane::Strings)
                .map(|(_, panel)| panel.clone())
                .expect("Strings pane");
            // This is the dock-side removal performed by the tab's × handler; it
            // intentionally bypasses `Shell::close_pane`.
            shell.update(cx, |shell, cx| {
                shell.area.update(cx, |area, cx| {
                    area.remove_panel(target, window, cx);
                });
            });
            window.render_frame(cx);
            assert!(!shell.read(cx).open_panes(cx).contains(&Pane::Strings));

            let view_row = menu_items(4, lang)
                .iter()
                .position(|(_, action)| *action == MenuAction::Focus(Pane::Strings))
                .expect("Strings is listed by the View menu");
            window.click(("menu", 4usize), cx);
            window.render_frame(cx);
            window.click(("menu-item", view_row), cx);
            window.render_frame(cx);
            assert!(
                shell.read(cx).open_panes(cx).contains(&Pane::Strings),
                "View → Strings must re-add a pane closed with its tab ×"
            );
            assert_eq!(shell.read(cx).last_focused, Some(Pane::Strings));

            // Running the same menu entry while it is open must focus the existing
            // tab instead of adding a duplicate.
            window.click(("menu", 4usize), cx);
            window.render_frame(cx);
            window.click(("menu-item", view_row), cx);
            window.render_frame(cx);
            let strings_tabs = shell
                .read(cx)
                .open_panes(cx)
                .into_iter()
                .filter(|kind| *kind == Pane::Strings)
                .count();
            assert_eq!(strings_tabs, 1);
        })
        .unwrap();
    }
    #[gpui_kit::test]
    fn active_index_survives_set_center(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                let panes = shell.panes.clone();
                let pane = |kind: Pane| {
                    panes
                        .iter()
                        .find(|(other, _)| *other == kind)
                        .map(|(_, entity)| entity.clone())
                        .expect("pane")
                };
                let tabs = DockLayout::tabs()
                    .panel(pane(Pane::View))
                    .panel(pane(Pane::Hex))
                    .active_index(1);
                shell.area.update(cx, |area, cx| {
                    area.set_center(tabs, window, cx);
                });
            });
        })
        .unwrap();
        let dump = dumped_names(&shell, cx);
        assert!(
            dump.contains("\"active_index\":1"),
            "active_index should be 1: {dump}"
        );
    }
    #[gpui_kit::test]
    fn menu_bar_opens_and_every_menu_has_items(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("menu", 4usize), cx);
        })
        .unwrap();
        assert_eq!(cx.update(|cx| shell.read(cx).open_menu), Some(4));
        // Every dropdown has at least one item; View lists all panes, the AI sidebar and
        // the three zoom controls (the MCP panel is a window now, from the MCP menu).
        for index in 0..9 {
            let items = menu_items(index, crate::i18n::Lang::Zh);
            assert!(!items.is_empty(), "menu {index} has no items");
        }
        assert_eq!(
            menu_items(4, crate::i18n::Lang::Zh).len(),
            crate::panes::Pane::all().len() + 1 + 3
        );
        // Picking an entry closes the menu and runs the action.
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("menu-item", 4usize), cx);
        })
        .unwrap();
        let (open, focused) = cx.update(|cx| {
            let shell = shell.read(cx);
            (shell.open_menu, shell.last_focused)
        });
        assert_eq!(open, None, "the menu closes after a pick");
        assert!(focused.is_some(), "a pane should be focused");
    }

    /// The Window menu lists the tabs that are actually open in the dock: the
    /// dynamic part comes from the live layout tree, so closing a pane removes
    /// it and reopening brings it back. The fixed commands follow a divider.
    #[gpui_kit::test]
    fn window_menu_lists_only_the_open_dock_tabs(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        let lang = crate::i18n::Lang::Zh;
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let open = shell.read(cx).open_panes(cx);
            assert_eq!(open.len(), 11, "default desktop: {open:?}");
            for closed in [Pane::Names, Pane::Segments, Pane::GraphOverview] {
                assert!(!open.contains(&closed), "{closed:?} is not docked at start");
            }
            for kind in [Pane::View, Pane::Functions, Pane::Output, Pane::Ai] {
                assert!(open.contains(&kind), "{kind:?} is docked at start");
            }
            window.click(("menu", 6usize), cx);
            window.render_frame(cx);
            for (i, kind) in open.iter().enumerate() {
                assert_eq!(
                    window.find(("menu-item", i)).label(),
                    Some(kind.title(lang)),
                    "Window menu entry {i} should be the open pane {kind:?}"
                );
            }
            // The dynamic part ends with a divider, then the fixed commands.
            assert!(
                window.try_find(("menu-item", open.len())).is_none(),
                "the divider is not a command"
            );
            assert!(window.try_find(("menu-separator", open.len())).is_some());
            assert_eq!(
                window.find(("menu-item", open.len() + 1)).label(),
                Some("重置布局")
            );
            assert_eq!(
                window.find(("menu-item", open.len() + 2)).label(),
                Some("关闭当前面板")
            );
            // Close Strings: it leaves both the dock tree and the Window menu.
            window.click(("menu", 6usize), cx);
            window.render_frame(cx);
            shell.update(cx, |shell, cx| shell.close_pane(Pane::Strings, window, cx));
            window.render_frame(cx);
            window.click(("menu", 6usize), cx);
            window.render_frame(cx);
            let open = shell.read(cx).open_panes(cx);
            assert_eq!(open.len(), 10);
            assert!(!open.contains(&Pane::Strings));
            for (i, kind) in open.iter().enumerate() {
                assert_eq!(
                    window.find(("menu-item", i)).label(),
                    Some(kind.title(lang))
                );
            }
            assert_eq!(
                window.find(("menu-item", open.len() + 1)).label(),
                Some("重置布局")
            );
            // Focusing it docks the pane again and the Window menu lists it.
            shell.update(cx, |shell, cx| shell.focus_pane(Pane::Strings, window, cx));
            window.render_frame(cx);
            let open = shell.read(cx).open_panes(cx);
            assert!(open.contains(&Pane::Strings));
            let strings_row = open
                .iter()
                .position(|kind| *kind == Pane::Strings)
                .expect("Strings is back in the dock");
            assert_eq!(
                window.find(("menu-item", strings_row)).label(),
                Some("字符串")
            );
        })
        .unwrap();
    }

    /// The Window menu marks the current window and clicking another entry
    /// switches to it; the mark follows the active tab, including between tab
    /// groups.
    #[gpui_kit::test]
    fn window_menu_checks_the_current_window_and_click_switches(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                shell.read(cx).current_pane(window, cx),
                Some(Pane::View),
                "without a project the listing is the current window"
            );
            window.click(("menu", 6usize), cx);
            window.render_frame(cx);
            let open = shell.read(cx).open_panes(cx);
            for (i, kind) in open.iter().enumerate() {
                assert_eq!(
                    window.find(("menu-item", i)).selected(),
                    Some(*kind == Pane::View),
                    "only the current window is checked ({kind:?})"
                );
            }
            assert_eq!(
                window.find(("menu-item", open.len() + 1)).selected(),
                None,
                "fixed commands are not window entries"
            );
            // Pick Pseudocode from the Window menu.
            let pseudo = open
                .iter()
                .position(|kind| *kind == Pane::Pseudo)
                .expect("pseudocode tab");
            window.click(("menu-item", pseudo), cx);
            window.render_frame(cx);
            assert_eq!(
                shell.read(cx).open_menu,
                None,
                "picking a window closes the menu"
            );
            assert_eq!(shell.read(cx).last_focused, Some(Pane::Pseudo));
            assert_eq!(shell.read(cx).current_pane(window, cx), Some(Pane::Pseudo));
            // Reopen: the check mark moved with the active tab.
            window.click(("menu", 6usize), cx);
            window.render_frame(cx);
            let open = shell.read(cx).open_panes(cx);
            for (i, kind) in open.iter().enumerate() {
                assert_eq!(
                    window.find(("menu-item", i)).selected(),
                    Some(*kind == Pane::Pseudo),
                    "the check should follow the active window ({kind:?})"
                );
            }
            // A tab living in another tab group can be switched to as well.
            let output = open
                .iter()
                .position(|kind| *kind == Pane::Output)
                .expect("output window");
            window.click(("menu-item", output), cx);
            window.render_frame(cx);
            assert_eq!(shell.read(cx).last_focused, Some(Pane::Output));
            assert_eq!(shell.read(cx).current_pane(window, cx), Some(Pane::Output));
        })
        .unwrap();
    }

    /// A tab picked with the mouse never went through a menu or shortcut, so
    /// this covers the focus-based current-window detection: the Window menu
    /// still marks the tab the user clicked, even after clicking the menu bar
    /// moves focus to the shell.
    #[gpui_kit::test]
    fn window_menu_marks_a_mouse_picked_tab(cx: &mut TestAppContext) {
        use gpui_kit::Focusable as _;
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let hex = shell
                .read(cx)
                .panes
                .iter()
                .find(|(kind, _)| *kind == Pane::Hex)
                .map(|(_, pane)| pane.clone())
                .expect("Hex pane");
            // What clicking the Hex tab does in the dock: make it the active
            // tab and focus its panel handle, without `Shell::focus_pane`.
            shell.update(cx, |shell, cx| {
                let id = PanelId::from(hex.entity_id());
                shell
                    .area
                    .update(cx, |area, cx| area.select_panel(id, window, cx));
                window.focus(&hex.read(cx).focus_handle(cx), cx);
            });
            window.render_frame(cx);
            assert_eq!(
                shell.read(cx).last_focused,
                Some(Pane::View),
                "a mouse tab pick leaves the last menu/shortcut target alone"
            );
            assert_eq!(shell.read(cx).current_pane(window, cx), Some(Pane::Hex));
            window.click(("menu", 6usize), cx);
            window.render_frame(cx);
            let open = shell.read(cx).open_panes(cx);
            let hex_row = open
                .iter()
                .position(|kind| *kind == Pane::Hex)
                .expect("Hex tab");
            assert_eq!(
                window.find(("menu-item", hex_row)).selected(),
                Some(true),
                "the mouse-picked tab is the current window"
            );
            let view_row = open
                .iter()
                .position(|kind| *kind == Pane::View)
                .expect("View tab");
            assert_eq!(window.find(("menu-item", view_row)).selected(), Some(false));
        })
        .unwrap();
    }

    /// Closing from the Window menu closes the pane it marks as current (not a
    /// stale shortcut target), and Reset layout still follows the divider.
    #[gpui_kit::test]
    fn window_menu_closes_the_current_window_and_keeps_reset(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            shell.update(cx, |shell, cx| {
                shell.focus_pane(Pane::Functions, window, cx)
            });
            window.render_frame(cx);
            window.click(("menu", 6usize), cx);
            window.render_frame(cx);
            let open = shell.read(cx).open_panes(cx);
            let functions = open
                .iter()
                .position(|kind| *kind == Pane::Functions)
                .expect("functions window");
            assert_eq!(
                window.find(("menu-item", functions)).selected(),
                Some(true),
                "Functions is the current window"
            );
            let close = open.len() + 2;
            assert_eq!(
                window.find(("menu-item", close)).label(),
                Some("关闭当前面板")
            );
            window.click(("menu-item", close), cx);
            window.render_frame(cx);
            let open = shell.read(cx).open_panes(cx);
            assert!(
                !open.contains(&Pane::Functions),
                "Close current window closes the marked pane, not a stale shortcut target: open={open:?}"
            );
            // Reset layout still follows the reduced list, behind its divider.
            window.click(("menu", 6usize), cx);
            window.render_frame(cx);
            let open = shell.read(cx).open_panes(cx);
            assert_eq!(open.len(), 10);
            let reset = open.len() + 1;
            assert_eq!(window.find(("menu-item", reset)).label(), Some("重置布局"));
            window.click(("menu-item", reset), cx);
            window.render_frame(cx);
            let open = shell.read(cx).open_panes(cx);
            assert_eq!(open.len(), 11);
            assert!(
                open.contains(&Pane::Functions),
                "Reset layout brings the default panes back"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn search_menu_explicitly_activates_the_lists_search_box(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            shell.update(cx, |shell, cx| {
                shell.focus_pane(Pane::Strings, window, cx);
            });
            window.render_frame(cx);
            assert_eq!(
                window.find("list-filter-list-strings").focused(),
                Some(false),
                "merely selecting a tab keeps search inactive"
            );
            shell.update(cx, |shell, cx| {
                shell.run_menu_action(MenuAction::Filter(Pane::Strings), window, cx);
            });
            window.render_frame(cx);
            assert_eq!(
                window.find("list-filter-list-strings").focused(),
                Some(true),
                "choosing 搜索 → 搜索字符串 explicitly activates its search box"
            );
        })
        .unwrap();
    }

    #[test]
    fn xrefs_sit_in_the_jump_menu_and_help_keeps_only_about() {
        // IDA lists both directions in its Jump menu and leaves Help for About; the
        // gpui bar had the `to` item filed under Help, which this pins down.
        let jump: Vec<MenuAction> = menu_items(2, crate::i18n::Lang::Zh)
            .into_iter()
            .map(|(_, action)| action)
            .collect();
        assert_eq!(
            jump.first(),
            Some(&MenuAction::Goto),
            "jump order: {jump:?}"
        );
        assert!(
            jump.contains(&MenuAction::XrefsTo),
            "`xrefs to` belongs to the Jump menu: {jump:?}"
        );
        assert!(
            jump.contains(&MenuAction::XrefsFrom),
            "`xrefs from` belongs to the Jump menu: {jump:?}"
        );
        let help: Vec<MenuAction> = menu_items(8, crate::i18n::Lang::Zh)
            .into_iter()
            .map(|(_, action)| action)
            .collect();
        assert_eq!(
            help,
            vec![MenuAction::About],
            "Help holds About only: {help:?}"
        );
    }

    #[gpui_kit::test]
    fn the_jump_menu_xrefs_items_query_the_cursor_address(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let path = make_analyzed_test_project("jump-xrefs");
        let (handle, shell) = open_shell_with(cx, Some(path));
        cx.update(|cx| cx.background_executor().run_until_parked());
        cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
            .unwrap();
        let cursor = cx.update(|cx| {
            shell
                .read(cx)
                .workspace
                .read(cx)
                .disasm
                .read(cx)
                .cursor_addr()
        });
        assert!(cursor.is_some(), "the listing needs a cursor address");
        // `交叉引用` must run the `to` query and `引用出去` the `from` one: the menu used
        // to point both ends at the same palette index.
        for (action, label) in [
            (MenuAction::XrefsTo, "交叉引用"),
            (MenuAction::XrefsFrom, "引用出去"),
        ] {
            cx.update_window(handle.into(), |_, window, cx| {
                shell.update(cx, |shell, cx| shell.run_menu_action(action, window, cx));
            })
            .unwrap();
            cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
                .unwrap();
            let title = cx.update(|cx| shell.read(cx).workspace.read(cx).xrefs_title.clone());
            assert!(
                title.starts_with(label),
                "menu {action:?} should ask `{label}`, got {title:?}"
            );
        }
    }

    #[gpui_kit::test]
    fn choosing_a_language_reaches_every_view(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        let handle: gpui_kit::AnyWindowHandle = handle.into();
        let zh = crate::i18n::Lang::Zh;
        let en = crate::i18n::Lang::En;
        // A saved Chinese start, the way the submenu would find it.
        cx.update(|cx| {
            shell.update(cx, |shell, cx| {
                shell.workspace.update(cx, |workspace, cx| {
                    workspace.lang = zh;
                    workspace
                        .lang_cell
                        .store(zh.code_u8(), std::sync::atomic::Ordering::Relaxed);
                    // Pin the setup hint: a fresh workspace reads the machine's real
                    // ai-settings.json, and this test checks the translated status text.
                    workspace.ai.configured = false;
                    workspace.ai.status = crate::workspace::AiStatus::Disabled;
                    cx.notify();
                });
            });
        });
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.run_menu_action(MenuAction::SetLang(en), window, cx)
            });
            window.render_frame(cx);
        })
        .unwrap();
        use gpui_kit::component::dock::BasePanel as _;
        cx.update(|cx| {
            let shell = shell.read(cx);
            let workspace = shell.workspace.read(cx);
            assert_eq!(
                workspace.lang, en,
                "the language choice must reach the workspace"
            );
            assert_eq!(
                workspace
                    .lang_cell
                    .load(std::sync::atomic::Ordering::Relaxed),
                en.code_u8(),
                "the shared cell feeds the dock and the listing"
            );
            // The AI status is a value, so it renders in the new language too.
            assert_eq!(
                workspace.ai.status.text(en),
                "AI: click here to open settings and configure a model and key"
            );
            // The log is stored per language: old lines follow the switch as well.
            assert_eq!(workspace.log_rows(en).len(), workspace.log_rows(zh).len());
            let functions = shell
                .panes
                .iter()
                .find(|(kind, _)| *kind == Pane::Functions)
                .expect("the functions pane exists")
                .1
                .read(cx);
            assert_eq!(functions.panel_name(), "Functions");
        });
    }

    #[gpui_kit::test]
    fn options_language_submenu_lists_chinese_and_english_and_switches(cx: &mut TestAppContext) {
        use crate::i18n::Lang;
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        let handle: gpui_kit::AnyWindowHandle = handle.into();
        let options = menu_items(5, Lang::Zh);
        let language_row = options
            .iter()
            .position(|(_, action)| *action == MenuAction::LanguageSubmenu)
            .expect("Options has a Language submenu entry");
        assert_eq!(options[language_row].0, "语言");
        let english_options = menu_items(5, Lang::En);
        let english_language_row = english_options
            .iter()
            .position(|(_, action)| *action == MenuAction::LanguageSubmenu)
            .expect("Options has a Language submenu entry");
        assert_eq!(english_language_row, language_row);
        assert_eq!(english_options[english_language_row].0, "Language");
        assert!(
            !options
                .iter()
                .any(|(_, action)| matches!(action, MenuAction::SetLang(_))),
            "the language choices live only in the submenu"
        );
        let choices = language_menu_items();
        assert_eq!(
            choices
                .iter()
                .map(|(label, _)| label.as_str())
                .collect::<Vec<_>>(),
            ["中文", "English"]
        );
        assert_eq!(choices[0].1, MenuAction::SetLang(Lang::Zh));
        assert_eq!(choices[1].1, MenuAction::SetLang(Lang::En));

        // Clicking Options → Language opens the next level without dismissing
        // the Options dropdown or switching the language yet.
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click(("menu", 5usize), cx);
            window.render_frame(cx);
            window.hover(("menu-item", language_row), cx);
            window.render_frame(cx);
            assert!(
                window.try_find(("language-item", 0usize)).is_some(),
                "hovering Language opens the next level"
            );
            window.click(("menu-item", language_row), cx);
            window.render_frame(cx);
            assert_eq!(window.find(("language-item", 0usize)).label(), Some("中文"));
            assert_eq!(
                window.find(("language-item", 1usize)).label(),
                Some("English")
            );
            window.click(("language-item", 1usize), cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| {
            let shell = shell.read(cx);
            let workspace = shell.workspace.read(cx);
            assert_eq!(workspace.lang, Lang::En, "English was selected explicitly");
            assert_eq!(
                workspace
                    .lang_cell
                    .load(std::sync::atomic::Ordering::Relaxed),
                Lang::En.code_u8(),
                "the shared cell reaches the panes and listing"
            );
            assert_eq!(shell.open_menu, None, "a language pick closes the menu");
            assert_eq!(shell.submenu, None);
        });

        // Reopen the menu in English and pick the default language back.
        cx.update_window(handle, |_, window, cx| {
            window.click(("menu", 5usize), cx);
            window.render_frame(cx);
            assert_eq!(
                window.find(("menu-item", language_row)).label(),
                Some("Language"),
                "the submenu title follows the active interface language"
            );
            window.click(("menu-item", language_row), cx);
            window.render_frame(cx);
            window.click(("language-item", 0usize), cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| {
            let workspace = shell.read(cx).workspace.read(cx);
            assert_eq!(workspace.lang, Lang::Zh, "中文 can be picked again");
            assert_eq!(
                workspace
                    .lang_cell
                    .load(std::sync::atomic::Ordering::Relaxed),
                Lang::Zh.code_u8()
            );
        });
    }

    #[gpui_kit::test]
    fn the_mcp_window_opens_once_and_raises_the_same_window(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        let handle: gpui_kit::AnyWindowHandle = handle.into();
        let before = cx.update(|cx| cx.windows().len());
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| shell.open_mcp_window(window, cx));
        })
        .unwrap();
        let opened = cx.update(|cx| cx.windows().len());
        assert_eq!(opened, before + 1, "the panel opens in its own window");
        assert!(cx.update(|cx| shell.read(cx).mcp_window.is_some()));
        // The menu entry raises the window that is already open instead of stacking another.
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| shell.open_mcp_window(window, cx));
        })
        .unwrap();
        assert_eq!(cx.update(|cx| cx.windows().len()), opened);
    }

    #[gpui_kit::test]
    fn options_menu_offers_ai_settings_and_the_window_opens_once(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        let handle: gpui_kit::AnyWindowHandle = handle.into();
        let items = menu_items(5, crate::i18n::Lang::Zh);
        assert!(
            items
                .iter()
                .any(|(_, action)| *action == MenuAction::AiSettings),
            "Options has an AI settings entry: {items:?}"
        );
        let before = cx.update(|cx| cx.windows().len());
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.run_menu_action(MenuAction::AiSettings, window, cx)
            });
        })
        .unwrap();
        let opened = cx.update(|cx| cx.windows().len());
        assert_eq!(opened, before + 1, "AI settings open in their own window");
        assert!(cx.update(|cx| shell.read(cx).ai_window.is_some()));
        // The gear / menu entry raises the window that is already open instead of
        // stacking another one.
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| shell.open_ai_window(window, cx));
        })
        .unwrap();
        assert_eq!(cx.update(|cx| cx.windows().len()), opened);
    }

    #[gpui_kit::test]
    fn recent_menu_attaches_to_file_and_opens_its_project(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let project = make_test_project("open");
        let project_text = project.display().to_string();
        let (handle, shell) = open_shell(cx);
        cx.update(|cx| {
            shell.update(cx, |shell, _| {
                shell.recent = vec![project_text.clone()];
            })
        });
        let handle: gpui_kit::AnyWindowHandle = handle.into();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click(("menu", 0usize), cx);
            window.render_frame(cx);
            window.hover(("menu-item", 3usize), cx);
            window.render_frame(cx);
            assert!(
                window.try_find("recent-submenu").is_some(),
                "hovering Recent opens its submenu"
            );

            let row = window.find(("menu-item", 3usize)).bounds();
            let submenu = window.find("recent-submenu").bounds();
            assert!(
                submenu.origin.x >= row.origin.x + row.size.width - px(2.0)
                    && submenu.origin.x <= row.origin.x + row.size.width + px(4.0),
                "the submenu sits beside the Recent row: {submenu:?}, {row:?}"
            );
            assert!(
                submenu.origin.y >= row.origin.y - px(2.0)
                    && submenu.origin.y <= row.origin.y + px(2.0),
                "the submenu aligns with the Recent row: {submenu:?}, {row:?}"
            );
            assert!(
                submenu.origin.x + submenu.size.width < px(1000.0),
                "the submenu is no longer pinned to the far-right window edge: {submenu:?}"
            );

            window.hover(("menu-item", 0usize), cx);
            window.render_frame(cx);
            assert!(
                window.try_find("recent-submenu").is_none(),
                "hovering another row closes the submenu"
            );

            window.hover(("menu-item", 3usize), cx);
            window.render_frame(cx);
            window.click(("menu-item", 3usize), cx);
            window.render_frame(cx);
            assert!(
                window.try_find("recent-submenu").is_some(),
                "clicking Recent keeps its submenu open"
            );
            window.click(("recent-item", 0usize), cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| {
            let shell = shell.read(cx);
            assert_eq!(shell.open_menu, None, "picking a project closes the menu");
            assert_eq!(shell.submenu, None);
            assert!(shell.workspace.read(cx).has_session());
            assert_eq!(
                shell.workspace.read(cx).last_project.as_deref(),
                Some(project_text.as_str())
            );
            assert_eq!(shell.recent.first(), Some(&project_text));
        });
        let _ = std::fs::remove_file(project);
    }

    #[gpui_kit::test]
    fn project_passed_at_startup_enters_the_recent_list(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let project = make_test_project("startup");
        let project_text = project.display().to_string();
        let (_handle, shell) = open_shell_with(cx, Some(project.clone()));
        cx.update(|cx| {
            let shell = shell.read(cx);
            assert!(shell.workspace.read(cx).has_session());
            assert_eq!(shell.recent.first(), Some(&project_text));
        });
        let _ = std::fs::remove_file(project);
    }

    /// Navigating inside a project updates the per-project function map that
    /// gpui-state.json stores, independent of dock/theme/other projects.
    #[gpui_kit::test]
    fn persisted_state_tracks_each_projects_current_function(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let project = make_analyzed_test_project("last-function");
        let key = crate::persist::project_key(&project);
        let (handle, shell) = open_shell_with(cx, Some(project.clone()));
        let handle: gpui_kit::AnyWindowHandle = handle.into();
        let (initial, target) = cx.update(|cx| {
            let workspace = shell.read(cx).workspace.read(cx);
            let initial = workspace
                .disasm
                .read(cx)
                .first_addr()
                .expect("the opened listing has rows");
            let target = workspace
                .functions
                .iter()
                .map(|(addr, _)| recraft_common::Address(*addr))
                .find(|addr| *addr != initial)
                .expect("the fixture has another function");
            (initial, target)
        });

        // Once the dock has measured its slots, the next frames flush the
        // remembered function without any special exit path.
        cx.update_window(handle, |_, window, cx| {
            for _ in 0..4 {
                window.render_frame(cx);
            }
        })
        .unwrap();
        let state = cx.update(|cx| shell.read(cx).persisted_state(cx));
        assert_eq!(state.last_functions.get(&key).copied(), Some(initial.0));
        assert!(
            !cx.update(|cx| shell.read(cx).workspace.read(cx).view_dirty),
            "the saved function clears its pending flag"
        );

        cx.update(|cx| {
            shell.update(cx, |shell, cx| {
                shell
                    .workspace
                    .update(cx, |workspace, cx| workspace.jump_to(target, cx));
            });
        });
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        let state = cx.update(|cx| shell.read(cx).persisted_state(cx));
        assert_eq!(
            state.last_functions.get(&key).copied(),
            Some(target.0),
            "the function chosen before exiting is what the next launch reads"
        );
        assert_eq!(
            cx.update(|cx| {
                shell
                    .read(cx)
                    .workspace
                    .read(cx)
                    .disasm
                    .read(cx)
                    .first_addr()
            }),
            Some(target),
            "the views switched to the function before it was saved"
        );
        let _ = std::fs::remove_file(&project);
    }

    #[gpui_kit::test]
    fn failed_recent_project_keeps_the_current_session_and_is_removed(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let current = make_test_project("current");
        let current_text = current.display().to_string();
        let missing = std::env::temp_dir().join(format!(
            "recraft-recent-missing-{}.rcraft",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&missing);
        let missing_text = missing.display().to_string();
        let (handle, shell) = open_shell_with(cx, Some(current.clone()));
        let handle: gpui_kit::AnyWindowHandle = handle.into();
        cx.update(|cx| {
            shell.update(cx, |shell, _| {
                shell.recent = vec![missing_text.clone(), current_text.clone()];
            })
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click(("menu", 0usize), cx);
            window.render_frame(cx);
            window.click(("menu-item", 3usize), cx);
            window.render_frame(cx);
            window.click(("recent-item", 0usize), cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| {
            let shell = shell.read(cx);
            let workspace = shell.workspace.read(cx);
            assert!(workspace.has_session(), "the current project stays open");
            assert_eq!(
                workspace.last_project.as_deref(),
                Some(current_text.as_str())
            );
            assert_eq!(shell.recent, vec![current_text.clone()]);
            assert_eq!(shell.open_menu, None);
            assert_eq!(shell.submenu, None);
            let log = workspace.log_rows(crate::i18n::Lang::Zh);
            assert!(
                log.iter()
                    .any(|(_, line)| line.contains("最近工程打开失败")),
                "the failure is reported in the output pane: {log:?}"
            );
        });
        let _ = std::fs::remove_file(current);
    }
    #[gpui_kit::test]
    fn theme_toggle_switches_the_palette(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, _shell) = open_shell(cx);
        let before = cx.update(|_| crate::theme::theme());
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("menu", 5usize), cx);
            window.render_frame(cx);
            window.click(("menu-item", 0usize), cx);
        })
        .unwrap();
        let after = cx.update(|_| crate::theme::theme());
        assert_ne!(before, after, "the toggle should flip the palette");
        // The accessor follows the current theme, so panels repaint from it.
        assert_ne!(
            crate::theme::surface_0(),
            match after {
                crate::theme::ThemeKind::Dark => crate::theme::LIGHT.surface_0,
                crate::theme::ThemeKind::Light => crate::theme::DARK.surface_0,
            }
        );
    }
    #[gpui_kit::test]
    #[ignore]
    fn navigation_band_covers_the_segments_and_functions(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp/w3-notepad.rcraft");
        let (_handle, shell) = open_shell_with(cx, Some(path));
        cx.update(|cx| cx.background_executor().run_until_parked());
        let nav = cx.update(|cx| shell.read(cx).workspace.read(cx).nav.clone());
        assert!(!nav.is_empty(), "the band needs an address space");
        assert!(!nav.segments.is_empty(), "no segments classified");
        assert!(!nav.functions.is_empty(), "no function ranges");
        assert!(nav.base < nav.end);
        // Positions map the address space onto 0..=1.
        assert!((nav.position(nav.base) - 0.0).abs() < 1e-6);
        assert!((nav.position(nav.end) - 1.0).abs() < 1e-6);
        // Every span lies inside the band.
        for (start, end, _) in &nav.segments {
            assert!(
                *start >= nav.base && *end <= nav.end,
                "span {start:#x}..{end:#x}"
            );
        }
    }
    #[gpui_kit::test]
    #[ignore]
    fn xrefs_pane_mirrors_the_last_xref_query(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp/w3-notepad.rcraft");
        let (handle, shell) = open_shell_with(cx, Some(path));
        cx.update(|cx| cx.background_executor().run_until_parked());
        cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
            .unwrap();
        let filled = cx.update(|cx| {
            shell.update(cx, |shell, cx| {
                let workspace = shell.workspace.clone();
                workspace.update(cx, |workspace, cx| {
                    workspace.show_xrefs(
                        crate::workspace::XrefRequest {
                            addr: recraft_common::Address(0x1400_01008),
                            incoming: true,
                            origin: crate::workspace::XrefOrigin::Listing,
                            anchor: Some(crate::workspace::XrefAnchor::Instruction(
                                recraft_common::Address(0x1400_01008),
                            )),
                            name: None,
                            local: None,
                        },
                        cx,
                    );
                });
                let workspace = shell.workspace.read(cx);
                (
                    workspace.xrefs.len(),
                    workspace.rows_for("pane_xrefs").len(),
                    workspace.xrefs_title.clone(),
                )
            })
        });
        assert!(
            filled.0 > 0,
            "the xref query should return rows: {filled:?}"
        );
        assert_eq!(filled.0, filled.1, "the pane must read the same rows");
        assert!(filled.2.contains("交叉引用"), "title: {}", filled.2);
    }
    #[gpui_kit::test]
    #[ignore]
    fn function_rows_carry_segment_offset_and_length(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        // Tests run with the crate as CWD, so anchor at the repo root.
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp/w3-notepad.rcraft");
        let (handle, shell) = open_shell_with(cx, Some(path));
        // The project opens asynchronously; let the spawned task finish.
        cx.update(|cx| cx.background_executor().run_until_parked());
        for _ in 0..8 {
            cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
                .unwrap();
        }
        let rows = cx.update(|cx| shell.read(cx).workspace.read(cx).functions.clone());
        assert!(!rows.is_empty(), "the project should have functions");
        let text = &rows[0].1;
        println!("row0 = {text:?}");
        // name + "seg+offset" + "length"
        assert!(
            text.split_whitespace().count() >= 3,
            "expected name/segment/length, got {text:?}"
        );
        assert!(
            text.contains(".text+"),
            "expected segment+offset, got {text:?}"
        );
    }
    #[gpui_kit::test]
    fn pane_shortcuts_select_the_right_pane(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        let focus = cx.update(|cx| shell.read(cx).focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("f9", cx);
        })
        .unwrap();
        assert_eq!(cx.update(|cx| shell.read(cx).last_focused), Some(Pane::Hex));
        cx.update_window(handle.into(), |_, window, cx| {
            window.press("f2", cx);
        })
        .unwrap();
        assert_eq!(
            cx.update(|cx| shell.read(cx).last_focused),
            Some(Pane::Functions)
        );
        cx.update_window(handle.into(), |_, window, cx| {
            window.press("f5", cx);
        })
        .unwrap();
        assert_eq!(
            cx.update(|cx| shell.read(cx).last_focused),
            Some(Pane::Pseudo)
        );
    }

    /// IDA's Strings window is Shift+F12. A closed Strings pane must be re-docked
    /// and brought to the front, while a bare F12 does nothing.
    #[gpui_kit::test]
    fn shift_f12_reopens_and_focuses_the_strings_pane(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        let focus = cx.update(|cx| shell.read(cx).focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            shell.update(cx, |shell, cx| shell.close_pane(Pane::Strings, window, cx));
            window.render_frame(cx);
            assert!(
                !shell.read(cx).open_panes(cx).contains(&Pane::Strings),
                "closing should drop the Strings tab"
            );
            window.focus(&focus, cx);
            window.press("f12", cx);
        })
        .unwrap();
        cx.update(|cx| {
            let shell = shell.read(cx);
            assert!(
                !shell.open_panes(cx).contains(&Pane::Strings),
                "bare F12 must not reopen Strings"
            );
            assert_ne!(shell.last_focused, Some(Pane::Strings));
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.press("shift-f12", cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| {
            let shell = shell.read(cx);
            assert!(
                shell.open_panes(cx).contains(&Pane::Strings),
                "Shift+F12 must re-dock the closed Strings pane"
            );
            assert!(
                shell.displayed_panes(cx).contains(&Pane::Strings),
                "Shift+F12 must bring Strings to the front"
            );
            assert_eq!(shell.last_focused, Some(Pane::Strings));
        });
        // Pressing it again while Strings is already the active tab (and now holds
        // keyboard focus) keeps a single instance rather than adding a duplicate tab.
        cx.update_window(handle.into(), |_, window, cx| {
            window.press("shift-f12", cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| {
            let shell = shell.read(cx);
            let tabs = shell
                .open_panes(cx)
                .into_iter()
                .filter(|kind| *kind == Pane::Strings)
                .count();
            assert_eq!(tabs, 1, "Shift+F12 must not duplicate the Strings pane");
            assert_eq!(shell.last_focused, Some(Pane::Strings));
        });
    }

    /// A custom binding replaces the built-in one for dispatch, and the shell's
    /// persisted state carries the override rather than the default.
    #[gpui_kit::test]
    fn custom_global_shortcut_replaces_the_default_and_is_persisted(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        let focus = cx.update(|cx| shell.read(cx).focus.clone());
        let workspace = cx.update(|cx| shell.read(cx).workspace.clone());
        cx.update(|cx| {
            let shared = workspace.read(cx).shortcuts.clone();
            crate::shortcuts::write(&shared)
                .set(
                    crate::shortcuts::ShortcutAction::PaneStrings,
                    crate::shortcuts::KeyChord::parse("alt-1").expect("alt-1"),
                )
                .expect("alt-1 is free");
            workspace.update(cx, |workspace, cx| workspace.shortcuts_changed(cx));
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("shift-f12", cx);
        })
        .unwrap();
        assert_ne!(
            cx.update(|cx| shell.read(cx).last_focused),
            Some(Pane::Strings),
            "the old default must no longer open Strings"
        );
        cx.update_window(handle.into(), |_, window, cx| {
            window.press("alt-1", cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| {
            let shell = shell.read(cx);
            assert_eq!(shell.last_focused, Some(Pane::Strings));
            let saved = shell.persisted_state(cx);
            assert_eq!(
                saved.shortcuts.get("pane.strings"),
                Some(&Some(
                    crate::shortcuts::KeyChord::parse("alt-1").expect("alt-1")
                ))
            );
        });
    }

    #[gpui_kit::test]
    fn options_menu_opens_the_shortcut_window_once(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        let options = menu_items(5, crate::i18n::Lang::Zh);
        assert!(
            options
                .iter()
                .any(|(_, action)| *action == MenuAction::Shortcuts),
            "Options has a keyboard-shortcuts entry: {options:?}"
        );
        let custom = crate::shortcuts::Shortcuts::default();
        let labels = menu_items_with(5, crate::i18n::Lang::En, Some(&custom));
        assert!(
            labels.iter().any(|(label, action)| {
                *action == MenuAction::Shortcuts
                    && label.contains("Keyboard shortcuts")
                    && label.contains("F1")
            }),
            "the menu label advertises the configured key: {labels:?}"
        );
        let before = cx.update(|cx| cx.windows().len());
        cx.update_window(handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.run_menu_action(MenuAction::Shortcuts, window, cx)
            });
        })
        .unwrap();
        let opened = cx.update(|cx| cx.windows().len());
        assert_eq!(opened, before + 1, "shortcuts open in their own window");
        assert!(cx.update(|cx| shell.read(cx).shortcuts_window.is_some()));
        cx.update_window(handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| shell.open_shortcuts_window(window, cx));
        })
        .unwrap();
        assert_eq!(
            cx.update(|cx| cx.windows().len()),
            opened,
            "the existing shortcut window is raised, not duplicated"
        );
    }

    /// IDA's Tab flips the focused listing to the Decompile tab (ADR-017 D5).
    #[gpui_kit::test]
    fn tab_in_the_listing_opens_the_decompile_tab(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/x64/corpus.exe");
        let bytes = std::fs::read(&fixture).expect("fixture binary");
        let project =
            std::env::temp_dir().join(format!("recraft-tab-{}.rcraft", std::process::id()));
        let _ = std::fs::remove_file(&project);
        recraft_core::Session::create(&project, &bytes, &mut |_, _| {}, &|| false)
            .expect("create project from binary");
        let (handle, shell) = open_shell_with(cx, Some(project.clone()));
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            // Clicking a row focuses the listing, which carries the `recraft-listing`
            // key context the Tab binding is scoped to.
            window.click(("disasm-row", 0usize), cx);
            window.press("tab", cx);
            window.render_frame(cx);
        })
        .unwrap();
        assert_eq!(
            cx.update(|cx| shell.read(cx).last_focused),
            Some(Pane::Pseudo),
            "Tab should select the Decompile tab"
        );
        // Tab again from the pseudocode goes back, like IDA's toggle. No second click:
        // selecting the tab must have moved the keyboard into the pseudocode.
        cx.update_window(handle.into(), |_, window, cx| {
            window.press("tab", cx);
            window.render_frame(cx);
        })
        .unwrap();
        assert_eq!(
            cx.update(|cx| shell.read(cx).last_focused),
            Some(Pane::View),
            "Tab in the pseudocode should return to the listing"
        );
        let _ = std::fs::remove_file(&project);
    }
    #[gpui_kit::test]
    fn startup_without_a_project_opens_on_the_listing(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        // A restored dock layout can be left on any tab; with no project the window
        // must still open on the listing, which hosts the welcome page.
        let (handle, shell) = open_shell(cx); // empty workspace: no project open
        assert_eq!(
            cx.update(|cx| shell.read(cx).last_focused),
            Some(Pane::View),
            "the first frame selects the listing"
        );
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find("welcome-import").is_some(),
                "the listing must show the welcome page"
            );
            // After startup the rule backs off: a tab picked by the user stays.
            shell.update(cx, |shell, cx| shell.focus_pane(Pane::Strings, window, cx));
            window.render_frame(cx);
            assert!(window.try_find("welcome-import").is_none());
        })
        .unwrap();
        assert_eq!(
            cx.update(|cx| shell.read(cx).last_focused),
            Some(Pane::Strings)
        );
    }

    #[gpui_kit::test]
    fn reset_layout_keeps_every_pane(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        // Names and segments are not part of the default layout any more (egui keeps
        // only the functions window on the left), so the list is explicit.
        let mut names = Vec::new();
        for pane in [
            Pane::View,
            Pane::Pseudo,
            Pane::Xrefs,
            Pane::Hex,
            Pane::Strings,
            Pane::Structs,
            Pane::Imports,
            Pane::Exports,
            Pane::Functions,
            Pane::Output,
            Pane::Ai,
        ] {
            names.push(pane.title(crate::i18n::Lang::Zh));
        }
        let before = dumped_names(&shell, cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            // 窗口 starts with the open windows and a divider; 重置布局 is the
            // first fixed command after them.
            let reset_index = shell.read(cx).open_panes(cx).len() + 1;
            window.click(("menu", 6usize), cx);
            window.render_frame(cx);
            window.click(("menu-item", reset_index), cx);
        })
        .unwrap();
        let after = dumped_names(&shell, cx);
        for name in names {
            assert!(after.contains(name), "reset dropped {name}");
        }
        assert!(!after.is_empty());
        let _ = before;
    }

    #[gpui_kit::test]
    fn closing_the_project_falls_back_to_the_empty_workspace(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("menu", 0usize), cx);
            window.render_frame(cx);
            window.click(("menu-item", 2usize), cx);
        })
        .unwrap();
        let (has_session, last_project) = cx.update(|cx| {
            let workspace = shell.read(cx).workspace.clone();
            let workspace = workspace.read(cx);
            (workspace.has_session(), workspace.last_project.clone())
        });
        assert!(!has_session, "closing should drop the session");
        assert!(last_project.is_none(), "closing should clear last_project");
        // With no project the window goes back to the listing's welcome page.
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find("welcome-import").is_some(),
                "closing the project must show the listing's welcome page"
            );
        })
        .unwrap();
    }

    #[test]
    fn reanalysis_is_only_enabled_once_a_project_is_open() {
        assert!(!menu_action_enabled(MenuAction::Analyze, false));
        assert!(menu_action_enabled(MenuAction::Analyze, true));
        assert!(menu_action_enabled(MenuAction::CancelAnalysis, true));
        assert!(menu_action_enabled(MenuAction::OpenProject, false));
    }

    #[test]
    fn menu_hover_has_a_distinct_surface_in_both_themes_and_skips_disabled_rows() {
        for palette in [crate::theme::DARK, crate::theme::LIGHT] {
            assert_ne!(palette.surface_2, palette.surface_1);
            assert_eq!(menu_hover_color(palette, true), Some(palette.surface_2));
            assert_eq!(menu_hover_color(palette, false), None);
        }
    }

    #[test]
    fn menu_title_advance_includes_the_tile_padding_and_gap() {
        for scale in [1.0, 1.5] {
            let label_width = 42.0;
            let expected = label_width + (2.0 * MENU_TITLE_PAD_X + MENU_BAR_GAP) * scale;
            let advance = menu_title_advance(label_width, scale);
            assert!(
                (advance - expected).abs() < f32::EPSILON,
                "menu title advance must include its hover tile padding: {advance} != {expected}"
            );
        }
    }

    /// IDA greys out `Reanalyze program` with no database loaded; the 选项 slot must
    /// stay visible but do nothing at all (no menu close, no log, no worker).
    #[gpui_kit::test]
    fn options_menu_reanalysis_is_inert_without_a_project(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        let slot = menu_items(5, crate::i18n::Lang::Zh).len();
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("menu", 5usize), cx);
            window.render_frame(cx);
        })
        .unwrap();
        let queued_before = cx.dispatcher.scheduler().pending_task_counts();
        cx.update_window(handle.into(), |_, window, cx| {
            window.click(("menu-item", slot), cx);
            window.render_frame(cx);
        })
        .unwrap();
        let queued_after = cx.dispatcher.scheduler().pending_task_counts();
        // Before the dropdown occluded the pointer, this click fell through to the
        // welcome page's "Import file…" button, which spawned a native file picker
        // (and blocked the test teardown for seconds until the dialog gave up).
        assert_eq!(
            queued_after.1, queued_before.1,
            "clicking a disabled menu row must not start background work behind the menu: \
             {queued_before:?} -> {queued_after:?}"
        );
        let (open, running, log) = cx.update(|cx| {
            let shell = shell.read(cx);
            let workspace = shell.workspace.read(cx);
            (
                shell.open_menu,
                workspace.analysis_running(),
                workspace.log_rows(crate::i18n::Lang::Zh),
            )
        });
        assert_eq!(
            open,
            Some(5),
            "a disabled entry must not close the menu or run"
        );
        assert!(!running, "no analysis job may start without a project");
        assert!(
            !log.iter().any(|(_, line)| line.contains("先打开一个工程")),
            "the disabled entry must be inert, not call start_analysis: {log:?}"
        );
    }

    /// IDA's analysis indicator offers `Reanalyze program` on right-click. ReCraft's
    /// indicator mirrors it; with no project open the entry is visible but disabled.
    #[gpui_kit::test]
    fn status_bar_indicator_menu_is_disabled_without_a_project(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.right_click("analysis-indicator", cx);
        })
        .unwrap();
        // The context menu entity is built in a deferred callback, then drawn
        // on the next frame.
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let item = window.find_by_label("重新分析");
            let id = item.path().last().cloned().expect("popup item path");
            // Popup items use bare integer ids, which collide with tab ids elsewhere;
            // scope the lookup to the indicator that owns the context menu.
            window.within("analysis-indicator").click(id, cx);
            window.render_frame(cx);
        })
        .unwrap();
        let (running, log) = cx.update(|cx| {
            let workspace = shell.read(cx).workspace.read(cx);
            (
                workspace.analysis_running(),
                workspace.log_rows(crate::i18n::Lang::Zh),
            )
        });
        assert!(!running, "no analysis job may start without a project");
        assert!(
            !log.iter().any(|(_, line)| line.contains("先打开一个工程")),
            "the disabled indicator entry must be inert: {log:?}"
        );
    }

    /// Right-clicking the status-bar analysis indicator starts a real re-analysis
    /// once a project is open (the IDA shortcut next to 选项 → 重新分析).
    #[gpui_kit::test]
    fn status_bar_indicator_starts_reanalysis(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/x64/corpus.exe");
        let bytes = std::fs::read(&fixture).expect("fixture binary");
        let project = std::env::temp_dir().join(format!(
            "recraft-shell-analysis-{}.rcraft",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&project);
        recraft_core::Session::create(&project, &bytes, &mut |_, _| {}, &|| false)
            .expect("create project from binary");
        let (handle, shell) = open_shell_with(cx, Some(project.clone()));
        cx.update(|cx| cx.background_executor().run_until_parked());
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.right_click("analysis-indicator", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let item = window.find_by_label("重新分析");
            let id = item.path().last().cloned().expect("popup item path");
            window.within("analysis-indicator").click(id, cx);
            window.render_frame(cx);
        })
        .unwrap();
        assert!(
            cx.update(|cx| shell.read(cx).workspace.read(cx).analysis_running()),
            "the indicator's menu should start the job"
        );
        for _ in 0..500 {
            if !cx.update(|cx| shell.read(cx).workspace.read(cx).analysis_running()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            cx.update(|cx| {
                shell.update(cx, |shell, cx| {
                    shell.workspace.update(cx, |workspace, cx| {
                        workspace.poll_analysis(cx);
                    });
                });
            });
        }
        assert!(
            !cx.update(|cx| shell.read(cx).workspace.read(cx).analysis_running()),
            "the analysis should finish within the loop"
        );
        let log = cx.update(|cx| {
            shell
                .read(cx)
                .workspace
                .read(cx)
                .log_rows(crate::i18n::Lang::Zh)
        });
        assert!(
            log.iter().any(|(_, line)| line.contains("分析完成")),
            "completion is logged: {log:?}"
        );
        let _ = std::fs::remove_file(&project);
    }

    /// Help → About carries the project's GitHub address and opens it.
    #[gpui_kit::test]
    fn about_card_shows_and_opens_the_project_github_page(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            shell.update(cx, |shell, cx| {
                shell.about_open = true;
                cx.notify();
            });
            window.render_frame(cx);
            let link = window.find("about-github");
            assert_eq!(link.label(), Some(env!("CARGO_PKG_REPOSITORY")));
            window.click("about-github", cx);
        })
        .unwrap();
        assert_eq!(
            cx.opened_url().as_deref(),
            Some(env!("CARGO_PKG_REPOSITORY"))
        );
        assert_eq!(
            env!("CARGO_PKG_REPOSITORY"),
            "https://github.com/qux-bbb/ReCraft"
        );
    }

    /// 关于 is an in-window modal: opening it takes keyboard focus away from
    /// the panes underneath, and closing gives focus back.
    #[gpui_kit::test]
    fn about_card_takes_keyboard_focus_and_gives_it_back(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, shell) = open_shell(cx);
        let shell_focus = cx.update(|cx| shell.read(cx).focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&shell_focus, cx);
            window.render_frame(cx);
            assert_eq!(window.focused(cx), Some(shell_focus.clone()));

            shell.update(cx, |shell, cx| {
                shell.run_menu_action(MenuAction::About, window, cx);
            });
            window.render_frame(cx);
            assert_eq!(
                window.find("about-card").focused(),
                Some(true),
                "About must own keyboard focus once it opens"
            );
            assert_ne!(
                window.focused(cx),
                Some(shell_focus.clone()),
                "focus must leave the window underneath"
            );

            // Shell shortcuts must not reach the panes while the modal is up.
            window.press("f9", cx);
            window.render_frame(cx);
            assert_eq!(
                shell.read(cx).last_focused,
                Some(Pane::View),
                "F9 must not drive the listing behind About"
            );
            // Tab must stay in the dialog rather than walk to panes underneath.
            window.press("tab", cx);
            window.render_frame(cx);
            assert_eq!(
                window.find("about-card").focused(),
                Some(true),
                "Tab must not escape the About card"
            );

            // Escape closes About and returns focus to where it was before.
            window.press("escape", cx);
            window.render_frame(cx);
            assert!(!shell.read(cx).about_open, "Escape should close About");
            assert!(
                window.try_find("about-card").is_none(),
                "the card must be gone after closing"
            );
            assert_eq!(
                window.focused(cx),
                Some(shell_focus),
                "closing About should return focus to the control that opened it"
            );
        })
        .unwrap();
    }

    #[cfg(feature = "kuna")]
    #[test]
    fn options_menu_offers_the_kuna_backend_toggle() {
        let items = menu_items(5, crate::i18n::Lang::Zh);
        assert!(
            items
                .iter()
                .any(|(_, action)| matches!(action, MenuAction::KunaBackend)),
            "the Kuna build should offer the experimental backend in Options: {items:?}"
        );
    }
}
