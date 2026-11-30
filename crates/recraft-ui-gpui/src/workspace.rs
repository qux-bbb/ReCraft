// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Session ownership for the gpui UI (ADR-016 S3).
//!
//! One `Workspace` owns the `Session`, the listing window and the snapshots the
//! side panes render. Panes never touch the session: they read an `Arc` snapshot
//! and call back into the workspace (`jump_to`, `extend`).

use std::path::Path;
use std::sync::Arc;

use gpui_kit::prelude::*;
use gpui_kit::{Context, Entity};

use recraft_common::Address;
use recraft_core::{ListingHints, ListingString, Session, StringEntry};

use crate::disasm::{self, Command, DisasmView, Item};

/// Rows fetched per listing page.
pub const WINDOW_ROWS: usize = 4_000;

type Rows = Arc<Vec<(u64, String)>>;

/// GUI-hosted MCP server (S8): bind, token and the shutdown flag.
pub struct McpState {
    pub running: bool,
    pub bind: String,
    pub token: String,
    pub status: String,
    shutdown: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl Default for McpState {
    fn default() -> Self {
        Self {
            running: false,
            bind: "127.0.0.1:8765".to_owned(),
            token: String::new(),
            status: "未启动".to_owned(),
            shutdown: None,
        }
    }
}

/// A 32-hex-char bearer token; `rand` is not a dependency, so hash the clock.
fn new_token() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x1234_5678_9abc_def0);
    let mut x = nanos ^ 0x9E37_79B9_7F4A_7C15;
    let mut out = String::with_capacity(32);
    for _ in 0..4 {
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        out.push_str(&format!("{:08x}", (x ^ (x >> 31)) as u32));
    }
    out
}
pub struct Workspace {
    pub disasm: Entity<DisasmView>,
    pub functions: Rows,
    pub names: Rows,
    pub strings: Rows,
    pub segments: Rows,
    /// Pseudo-C of the function that owns the current listing anchor.
    pub pseudo: Rows,
    pub pseudo_title: String,
    /// Hex dump around the current anchor.
    pub hex: Rows,
    /// CFG of the function that owns the anchor (S6).
    pub graph: Arc<crate::graph::GraphData>,
    /// Graph viewport (pan / zoom), kept here so panes stay stateless.
    pub graph_view: crate::graph::GraphViewState,
    pub imports: Rows,
    pub exports: Rows,
    /// Rolling action log (the Output pane).
    pub log: Rows,
    pub status: String,
    /// Project opened in this session (persisted for the next launch).
    pub last_project: Option<String>,
    /// GUI-hosted MCP server state.
    pub mcp: McpState,
    session: Option<Session>,
    /// Strings the row walk resolves literals with.
    strings_hint: Vec<ListingString>,
    /// Address the next page starts at; `None` = end of the walk.
    next_start: Option<Address>,
    /// First address of the loaded window (reload after an edit).
    anchor: Address,
}

impl Workspace {
    /// Empty workspace (no project): demo rows so the UI is explorable.
    pub fn demo(cx: &mut Context<Self>) -> Self {
        let disasm = cx.new(|cx| {
            DisasmView::new(
                disasm::demo_items(),
                "示例数据（传 <项目.rcraft> 打开真实工程）".to_owned(),
                cx,
            )
        });
        Self {
            disasm,
            functions: Arc::new(Vec::new()),
            names: Arc::new(Vec::new()),
            strings: Arc::new(Vec::new()),
            segments: Arc::new(Vec::new()),
            pseudo: Arc::new(Vec::new()),
            pseudo_title: String::new(),
            hex: Arc::new(Vec::new()),
            graph: Arc::new(crate::graph::GraphData::default()),
            graph_view: crate::graph::GraphViewState::default(),
            imports: Arc::new(Vec::new()),
            exports: Arc::new(Vec::new()),
            log: Arc::new(Vec::new()),
            status: "示例数据".to_owned(),
            last_project: None,
            mcp: McpState::default(),
            session: None,
            strings_hint: Vec::new(),
            next_start: None,
            anchor: Address::ZERO,
        }
    }

    pub fn open(path: &Path, cx: &mut Context<Self>) -> Self {
        let mut workspace = Self::demo(cx);
        let mut session = match Session::open(path) {
            Ok(session) => session,
            Err(error) => {
                workspace.status = format!("打开失败：{error}");
                return workspace;
            }
        };

        workspace.strings_hint = read_strings(&session);
        workspace.functions = Arc::new(
            session
                .functions_named()
                .unwrap_or_default()
                .into_iter()
                .map(|(function, name)| {
                    let label = name.unwrap_or_else(|| format!("sub_{:X}", function.start.0));
                    (function.start.0, label)
                })
                .collect(),
        );
        workspace.names = Arc::new(
            session
                .names()
                .unwrap_or_default()
                .into_iter()
                .map(|(addr, name)| (addr.0, name))
                .collect(),
        );
        workspace.strings = Arc::new(
            workspace
                .strings_hint
                .iter()
                .map(|row| (row.addr.0, format!("{:?}  ({} B)", row.text, row.len)))
                .collect(),
        );
        workspace.segments = Arc::new(
            session
                .segments()
                .iter()
                .map(|segment| {
                    (
                        segment.range.start.0,
                        format!(
                            "{}  {:016X}-{:016X}  {:?}",
                            segment.name, segment.range.start.0, segment.range.end.0, segment.perm
                        ),
                    )
                })
                .collect(),
        );
        workspace.status = path.display().to_string();
        workspace.last_project = Some(path.display().to_string());
        // Imports / exports snapshots (the egui UI reads the same image tables).
        {
            let image = session.image();
            let mut imports = Vec::new();
            for module in &image.imports {
                for function in &module.functions {
                    let api = match (&function.name, function.ordinal) {
                        (Some(name), _) if !name.is_empty() => name.clone(),
                        (_, Some(ordinal)) => format!("#{ordinal}"),
                        _ => continue,
                    };
                    imports.push((function.iat_va.0, format!("{}!{}", module.name, api)));
                }
            }
            workspace.imports = Arc::new(imports);
            workspace.exports = Arc::new(
                image
                    .exports
                    .iter()
                    .map(|export| {
                        let name = export
                            .name
                            .clone()
                            .unwrap_or_else(|| format!("#{}", export.ordinal));
                        let target = image.image_base.0 + u64::from(export.rva);
                        (
                            target,
                            format!("{name}  {}", export.forwarder.clone().unwrap_or_default()),
                        )
                    })
                    .collect(),
            );
        }
        workspace.push_log(format!("打开 {}", path.display()));

        let start = if std::env::var("RECRAFT_GPUI_GRAPH").is_ok() {
            // Screenshot hook: start on the function with the most blocks-ish range.
            session
                .functions()
                .ok()
                .and_then(|functions| {
                    functions
                        .into_iter()
                        .filter(|function| function.end.0.saturating_sub(function.start.0) < 4096)
                        .max_by_key(|function| function.end.0.saturating_sub(function.start.0))
                })
                .map(|function| function.start)
        } else {
            None
        }
        .or_else(|| workspace.functions.first().map(|(addr, _)| Address(*addr)))
        .unwrap_or_else(|| session.entry_point());
        let (items, next) = load_page(&workspace.strings_hint, &mut session, start);
        workspace.next_start = next;
        workspace.anchor = start;
        workspace.hex = Arc::new(hex_rows(&session, start));
        let (pseudo, pseudo_title) = pseudo_for(&mut session, start);
        workspace.pseudo = Arc::new(pseudo);
        workspace.pseudo_title = pseudo_title;
        workspace.graph = graph_for(&mut session, start);
        workspace.session = Some(session);
        let status = workspace.status.clone();
        workspace.disasm.update(cx, |disasm, cx| {
            disasm.replace(items, status);
            cx.notify();
        });
        // Screenshot hook: show the cross-reference window for the first row.
        if std::env::var("RECRAFT_GPUI_XREF").is_ok() {
            workspace.show_xrefs(start, true, cx);
        }
        // Screenshot hook: open the rename bar on the first row.
        if std::env::var("RECRAFT_GPUI_PROMPT").is_ok() {
            workspace.disasm.update(cx, |disasm, cx| {
                disasm.open_prompt(crate::disasm::PromptKind::Rename, start, String::new());
                cx.notify();
            });
        }
        // Screenshot/verification hook: start the MCP server on open.
        if std::env::var("RECRAFT_GPUI_MCP_START").is_ok() {
            workspace.mcp_start(cx);
        }
        workspace
    }

    /// Append the next page when the view reaches the bottom.
    pub fn extend(&mut self, cx: &mut Context<Self>) {
        let (Some(session), Some(start)) = (self.session.as_mut(), self.next_start) else {
            return;
        };
        let (items, next) = load_page(&self.strings_hint, session, start);
        self.next_start = next;
        if items.is_empty() {
            return;
        }
        self.disasm.update(cx, |disasm, cx| {
            disasm.append(items);
            cx.notify();
        });
    }

    /// Start the GUI-hosted MCP server on `mcp.bind` (read-only tools).
    pub fn mcp_start(&mut self, cx: &mut Context<Self>) {
        if self.mcp.running {
            return;
        }
        let Some(project) = self.last_project.clone().map(std::path::PathBuf::from) else {
            self.mcp.status = "先打开一个工程".to_owned();
            cx.notify();
            return;
        };
        let bind = self.mcp.bind.clone();
        let listener = match std::net::TcpListener::bind(&bind) {
            Ok(listener) => listener,
            Err(error) => {
                self.mcp.status = format!("端口不可用：{error}");
                cx.notify();
                return;
            }
        };
        if self.mcp.token.is_empty() {
            self.mcp.token = new_token();
        }
        let token = self.mcp.token.clone();
        let shutdown = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.mcp.shutdown = Some(shutdown.clone());
        std::thread::spawn(move || {
            let _ = recraft_mcp::serve_http_listener_until(
                listener,
                Some(&project),
                &token,
                false,
                shutdown,
            );
        });
        self.mcp.running = true;
        self.mcp.status = format!("监听 http://{bind}/mcp");
        self.push_log(format!("MCP 服务器启动 {bind}"));
        cx.notify();
    }

    /// Stop accepting new MCP connections (in-flight ones finish on their own).
    pub fn mcp_stop(&mut self, cx: &mut Context<Self>) {
        if let Some(flag) = self.mcp.shutdown.take() {
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.mcp.running = false;
        self.mcp.status = "已停止".to_owned();
        self.push_log("MCP 服务器停止".to_owned());
        cx.notify();
    }

    /// The client config snippet shown in the MCP panel.
    pub fn mcp_snippet(&self) -> String {
        let token = if self.mcp.token.is_empty() {
            "<token>"
        } else {
            &self.mcp.token
        };
        format!(
            "{{ \"mcp\": {{ \"servers\": {{ \"recraft\": {{ \"type\": \"remote\", \"url\": \"http://{}/mcp\", \"oauth\": false, \"headers\": {{ \"Authorization\": \"Bearer {}\" }} }} }} }} }}",
            self.mcp.bind, token
        )
    }

    /// Append one line to the Output pane (capped at 500 lines).
    fn push_log(&mut self, text: String) {
        let mut rows: Vec<(u64, String)> = (*self.log).clone();
        let ix = rows.len() as u64;
        rows.push((ix, text));
        if rows.len() > 500 {
            rows.remove(0);
        }
        self.log = Arc::new(rows);
    }

    /// Drain the listing view's commands and execute them against the session.
    pub fn handle_commands(&mut self, cx: &mut Context<Self>) {
        let commands = self.disasm.update(cx, |disasm, _| disasm.take_commands());
        for command in commands {
            match command {
                Command::XrefsTo(addr) => {
                    self.push_log(format!("交叉引用 {:016X}", addr.0));
                    self.show_xrefs(addr, true, cx);
                }
                Command::XrefsFrom(addr) => {
                    self.push_log(format!("引用出去 {:016X}", addr.0));
                    self.show_xrefs(addr, false, cx);
                }
                Command::Follow(addr) | Command::Goto(addr) => {
                    self.push_log(format!("跳转到 {:016X}", addr.0));
                    self.jump_to(addr, cx);
                }
                Command::Rename(addr, name) => {
                    self.push_log(format!("改名 {:016X} → {name}", addr.0));
                    self.edit(
                        cx,
                        recraft_core::Command::Rename {
                            addr,
                            name: Some(name),
                        },
                    );
                }
                Command::Comment(addr, text) => {
                    self.push_log(format!("注释 {:016X}", addr.0));
                    self.edit(
                        cx,
                        recraft_core::Command::SetComment {
                            addr,
                            kind: recraft_core::CommentKind::Regular,
                            text: if text.is_empty() { None } else { Some(text) },
                        },
                    );
                }
            }
        }
    }

    /// Apply a session edit, then reload the listing, lists and pseudo view.
    fn edit(&mut self, cx: &mut Context<Self>, command: recraft_core::Command) {
        {
            let Some(session) = self.session.as_mut() else {
                return;
            };
            if let Err(error) = session.execute(command) {
                let status = format!("命令失败：{error}");
                self.disasm.update(cx, |disasm, cx| {
                    disasm.replace(Vec::new(), status);
                    cx.notify();
                });
                return;
            }
            // A rename changes both the name and the function list.
            self.functions = Arc::new(
                session
                    .functions_named()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(function, name)| {
                        let label = name.unwrap_or_else(|| format!("sub_{:X}", function.start.0));
                        (function.start.0, label)
                    })
                    .collect(),
            );
            self.names = Arc::new(
                session
                    .names()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(addr, name)| (addr.0, name))
                    .collect(),
            );
        }
        self.reload(cx);
    }

    /// Re-read the listing window at the current anchor (after an edit).
    fn reload(&mut self, cx: &mut Context<Self>) {
        let anchor = self.anchor;
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let (items, next) = load_page(&self.strings_hint, session, anchor);
        self.next_start = next;
        let (pseudo, pseudo_title) = pseudo_for(session, anchor);
        self.pseudo = Arc::new(pseudo);
        self.pseudo_title = pseudo_title;
        self.hex = Arc::new(hex_rows(session, anchor));
        let status = self.status.clone();
        self.disasm.update(cx, |disasm, cx| {
            disasm.replace(items, status);
            cx.notify();
        });
    }

    /// Refresh the side-pane snapshots (names and functions change with renames).
    #[allow(dead_code)] // used by the S7 persistence path
    fn refresh_lists(&mut self, session: &mut Session) {
        self.functions = Arc::new(
            session
                .functions_named()
                .unwrap_or_default()
                .into_iter()
                .map(|(function, name)| {
                    let label = name.unwrap_or_else(|| format!("sub_{:X}", function.start.0));
                    (function.start.0, label)
                })
                .collect(),
        );
        self.names = Arc::new(
            session
                .names()
                .unwrap_or_default()
                .into_iter()
                .map(|(addr, name)| (addr.0, name))
                .collect(),
        );
    }

    /// `X` / `Ctrl+J`: list the xrefs of `addr` in IDA's window shape.
    fn show_xrefs(&mut self, addr: Address, incoming: bool, cx: &mut Context<Self>) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let entries = if incoming {
            session.xrefs_to(addr).unwrap_or_default()
        } else {
            session.xrefs_from(addr).unwrap_or_default()
        };
        let rows: Vec<(u64, String)> = entries
            .iter()
            .map(|entry| {
                let other = if incoming { entry.from } else { entry.to };
                let arrow = if other.0 < addr.0 { '↑' } else { '↓' };
                let kind = match entry.kind {
                    recraft_analysis::XREF_CALL => 'p',
                    recraft_analysis::XREF_JUMP => 'j',
                    recraft_analysis::XREF_DATA => 'd',
                    _ => '?',
                };
                (other.0, format!("{arrow}  {kind}"))
            })
            .collect();
        let title = format!(
            "{} {:016X}",
            if incoming {
                "交叉引用"
            } else {
                "引用出去"
            },
            addr.0
        );
        let count = rows.len();
        self.disasm.update(cx, |disasm, cx| {
            disasm.show_xrefs(format!("{title}（{count} 处）"), rows);
            cx.notify();
        });
    }

    /// Show `addr` as the first row (side-pane click, `G`, xref follow).
    pub fn jump_to(&mut self, addr: Address, cx: &mut Context<Self>) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let (items, next) = load_page(&self.strings_hint, session, addr);
        self.next_start = next;
        self.anchor = addr;
        self.hex = Arc::new(hex_rows(session, addr));
        if items.is_empty() {
            return;
        }
        let (pseudo, pseudo_title) = pseudo_for(session, addr);
        self.pseudo = Arc::new(pseudo);
        self.pseudo_title = pseudo_title;
        self.graph = graph_for(session, addr);
        let status = self.status.clone();
        self.disasm.update(cx, |disasm, cx| {
            disasm.replace(items, status);
            cx.notify();
        });
    }
}

/// Pseudo-C of the function containing `at`, as `(address, line)` rows.
///
/// `pseudocode_l2` falls back to the raw listing when the function is not in
/// the analysed set, so this always yields something to show.
fn pseudo_for(session: &mut Session, at: Address) -> (Vec<(u64, String)>, String) {
    let function_start = session
        .functions()
        .ok()
        .and_then(|functions| {
            functions
                .into_iter()
                .find(|function| at.0 >= function.start.0 && at.0 < function.end.0)
        })
        .map(|function| function.start)
        .unwrap_or(at);
    match recraft_decompile::pseudocode_l2(session, function_start) {
        Ok(code) => (
            code.lines
                .iter()
                .map(|line| (line.addr.0, line.text.clone()))
                .collect(),
            format!("sub_{:X}", function_start.0),
        ),
        Err(error) => (Vec::new(), format!("反编译失败：{error}")),
    }
}

/// Fetch one page of the listing walk.
fn load_page(
    strings_hint: &[ListingString],
    session: &mut Session,
    start: Address,
) -> (Vec<Item>, Option<Address>) {
    let hints = ListingHints {
        strings: strings_hint,
        literals: &[],
    };
    let lines = session
        .listing_rows(start, WINDOW_ROWS, hints)
        .unwrap_or_default();
    let next = lines
        .last()
        .and_then(|line| session.next_listing_row(line.addr, hints).ok().flatten());
    (disasm::items_from_lines(&lines), next)
}

/// The strings the listing resolves literals with (`lea rcx, aEnterFlag`).
fn read_strings(session: &Session) -> Vec<ListingString> {
    let rows: Vec<StringEntry> = session.strings().unwrap_or_default();
    rows.into_iter()
        .filter_map(|entry| {
            let text = session.string_at(entry.addr).ok().flatten()?;
            Some(ListingString {
                addr: entry.addr,
                len: entry.len,
                enc: entry.enc,
                text,
            })
        })
        .collect()
}

/// IDA-style hex dump around `at`: 16 bytes per row, ASCII gutter on the right.
fn hex_rows(session: &Session, at: Address) -> Vec<(u64, String)> {
    let mut rows = Vec::new();
    let mut addr = Address(at.0 & !0xF);
    for _ in 0..64 {
        let Ok(bytes) = session.read_bytes(addr, 16) else {
            break;
        };
        if bytes.is_empty() {
            break;
        }
        let mut hex = String::with_capacity(48);
        for i in 0..16 {
            match bytes.get(i) {
                Some(byte) => hex.push_str(&format!("{byte:02X} ")),
                None => hex.push_str("   "),
            }
        }
        let ascii: String = bytes
            .iter()
            .map(|byte| {
                if (0x20..0x7f).contains(byte) {
                    *byte as char
                } else {
                    '.'
                }
            })
            .collect();
        rows.push((addr.0, format!("{:016X}  {hex} {ascii}", addr.0)));
        addr = Address(addr.0 + 16);
    }
    rows
}

/// Build the function graph for the function containing `at`.
fn graph_for(session: &mut Session, at: Address) -> Arc<crate::graph::GraphData> {
    let function = session.functions().ok().and_then(|functions| {
        functions
            .into_iter()
            .find(|function| at.0 >= function.start.0 && at.0 < function.end.0)
    });
    let Some(function) = function else {
        return Arc::new(crate::graph::GraphData::default());
    };
    match recraft_analysis::build_cfg(session, function.start, function.end) {
        Ok(cfg) => Arc::new(crate::graph::layout(&cfg)),
        Err(_) => Arc::new(crate::graph::GraphData::default()),
    }
}
