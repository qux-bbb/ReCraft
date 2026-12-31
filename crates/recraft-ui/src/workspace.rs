// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Session ownership for the gpui UI (ADR-016 S3).
//!
//! One `Workspace` owns the `Session`, the listing window and the snapshots the
//! side panes render. Panes never touch the session: they read an `Arc` snapshot
//! and call back into the workspace (`jump_to`, `extend`).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use gpui_kit::prelude::*;
use gpui_kit::{Context, Entity};

use recraft_common::Address;
use recraft_core::{ListingHints, ListingString, Session, StringEntry};

use crate::disasm::{self, Command, DisasmView, Item};
use crate::i18n::{Lang, pick_owned};

/// Rows fetched per listing page.
/// Rows loaded per page. egui loads 400 (`DISASM_ROWS`); 4000 made every jump take
/// ~150 ms in debug builds, so keep the same budget.
pub const WINDOW_ROWS: usize = 400;
/// Rows fetched when a wheel-up reaches the top of the loaded listing. The old
/// egui view kept the same page size, small enough to prepend without a hitch.
const EARLIER_ROWS: usize = 50;
/// `function_cursor` when the listing anchor is not inside any listed function
/// (for example, when it sits on data). Every real row index is smaller.
const NO_FUNCTION_ROW: usize = usize::MAX;

type Rows = Arc<Vec<(u64, String)>>;

/// Where a cross-reference question was asked from.
///
/// IDA's `X` over the listing lists the references of the item *under the cursor*
/// (the operand's target, not the instruction that names it); the decompile view
/// first resolves the name the cursor is on. Following a row goes back to the view
/// the question came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XrefOrigin {
    Listing,
    Decompile,
}

/// Where the cursor stood when the window opened.
///
/// A listing cursor names one instruction; a decompile caret names a *statement*, and
/// the instruction that makes a reference can sit anywhere inside it, so the statement
/// is kept as an address range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XrefAnchor {
    Instruction(Address),
    Statement {
        start: Address,
        end: Option<Address>,
    },
}

impl XrefAnchor {
    /// The address IDA measures a row's Up/Down against.
    fn address(self) -> Address {
        match self {
            Self::Instruction(addr) => addr,
            Self::Statement { start, .. } => start,
        }
    }

    /// Whether a reference made at `site` is the one the cursor was on.
    fn matches(self, site: Address) -> bool {
        match self {
            Self::Instruction(addr) => site == addr,
            Self::Statement { start, end } => site >= start && end.is_none_or(|end| site < end),
        }
    }
}

/// One `X` / `Ctrl+J`: what to look up, from which view, and where the cursor was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XrefRequest {
    pub addr: Address,
    /// `true` for `xrefs to …`, `false` for `xrefs from …`.
    pub incoming: bool,
    pub origin: XrefOrigin,
    pub anchor: Option<XrefAnchor>,
    /// Symbol the decompile view resolved (`puts`, `sub_140001170`); titles the window.
    pub name: Option<String>,
    /// Local variable whose references are its uses in the decompiled function on
    /// screen, not address cross-references.
    pub local: Option<String>,
}

/// One row of the Strings pane: IDA's Strings window columns plus the decoded
/// text. Kept here (not reformatted into one string) so the pane can align the
/// address / length / type / text columns the way egui does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StringRow {
    pub addr: u64,
    /// Segment the address sits in; IDA prints `seg:addr` (`""` when none).
    pub segment: String,
    /// Text length in bytes (terminator excluded).
    pub len: u32,
    /// Encoding: see `recraft_analysis`'s `STRING_ENC_*`; UTF-16LE prints `C16`.
    pub enc: i64,
    pub text: String,
    /// The user hid or replaced this string (`string_override`), so "恢复" applies.
    pub overridden: bool,
}

impl StringRow {
    /// `seg:addr`, or the bare 16-digit address when the row has no segment.
    pub fn address_text(&self) -> String {
        if self.segment.is_empty() {
            format!("{:016X}", self.addr)
        } else {
            format!("{}:{:016X}", self.segment, self.addr)
        }
    }

    /// IDA's type letter: `C16` for UTF-16LE, `C` for everything else.
    pub fn encoding_text(&self) -> &'static str {
        if self.enc == recraft_analysis::STRING_ENC_UTF16LE {
            "C16"
        } else {
            "C"
        }
    }
}

/// The Strings pane's inline edit bar: which address, and the text being typed.
#[derive(Clone, Debug)]
pub struct StringEditDraft {
    pub addr: u64,
    pub text: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AiRole {
    User,
    Assistant,
    Tool,
    System,
    /// Streamed chain-of-thought (`reasoning_content`) shown as a collapsible block.
    Thinking,
}

pub struct AiMessage {
    pub role: AiRole,
    pub text: String,
    /// A thinking block starts expanded while it streams and folds when the turn moves
    /// on; clicking its header toggles this flag.
    pub open: bool,
}

/// One question handed to the persistent AI worker.
pub struct AiQuestion {
    pub text: String,
    /// Ask the provider for its reasoning pass (the panel's 思考 toggle).
    pub thinking: bool,
}

/// One event from the agent worker thread.
pub enum AiEvent {
    /// A model turn started; deltas that follow belong to a new answer bubble.
    TurnStart,
    /// A streamed piece of the model's chain-of-thought (`reasoning_content`).
    Reasoning(String),
    /// A streamed piece of the current answer.
    Delta(String),
    /// Drop the streamed narration: the model is calling tools, not answering yet.
    Retract,
    Tool(String),
    /// The final text of the answer, which supersedes what was streamed.
    Answer(String),
    Error(String),
}

/// AI sidebar state (S8). The agent runs on a worker thread with its own
/// `Session`, because `run_agent` needs `&mut Session` and `Session` is not
/// shareable across threads.
pub struct AiState {
    pub messages: Vec<AiMessage>,
    /// Vertical position of the chat transcript. Asking or analyzing returns it to
    /// the bottom; while the user reads older history, arriving text leaves it alone.
    pub chat_scroll: gpui_kit::ScrollHandle,
    pub input: String,
    pub busy: bool,
    pub status: AiStatus,
    /// Whether an enabled LLM provider was found at startup or saved from the settings
    /// window. The sidebar uses it to offer the setup prompt and to refuse an ask that
    /// could only fail, instead of handing it to the placeholder provider.
    pub configured: bool,
    pub focus: gpui_kit::FocusHandle,
    /// Events from the agent worker, drained by the shell's render loop. Visible to
    /// the shell tests that drive the platform's frame loop with a scripted worker.
    pub(crate) events: Option<std::sync::mpsc::Receiver<AiEvent>>,
    /// Question channel to the persistent worker (keeps the history).
    questions: Option<std::sync::mpsc::Sender<AiQuestion>>,
    /// A streamed assistant bubble is open and still receives deltas.
    streaming: bool,
    /// Prefix every question with the listing cursor row (egui has the same switch).
    pub attach_selection: bool,
    /// Ask the provider for its reasoning pass and display the streamed thinking.
    pub thinking: bool,
}

impl AiState {
    /// Whether the assistant bubble at `index` is still receiving streamed
    /// deltas. Only that bubble lacks a whole-answer copy action; earlier
    /// settled answers keep theirs while a follow-up streams.
    pub(crate) fn message_is_streaming(&self, index: usize) -> bool {
        self.streaming && index + 1 == self.messages.len()
    }
}
/// One Output line. Both languages are kept, so switching language re-renders the
/// log instead of leaving lines behind in the language they were written in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogLine {
    zh: String,
    en: String,
}

impl LogLine {
    fn new(zh: impl Into<String>, en: impl Into<String>) -> Self {
        Self {
            zh: zh.into(),
            en: en.into(),
        }
    }

    /// The line in `lang`.
    pub fn text(&self, lang: Lang) -> String {
        pick_owned(lang, self.zh.clone(), self.en.clone())
    }
}

/// One row of the IDA-style Imports table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportRow {
    pub address: u64,
    pub ordinal: Option<u16>,
    pub name: Option<String>,
    /// Module name as written by the image (for example `KERNEL32.dll`).
    pub library: String,
}

/// What the AI sidebar's status line says. Kept as a value (not a rendered string)
/// so a language switch re-renders it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AiStatus {
    /// No provider configured yet.
    Disabled,
    /// New chat; nothing to say yet.
    Empty,
    Ready,
    Thinking,
    /// Asked with no project open.
    NoProject,
    /// Saved, but the endpoint or key is still incomplete.
    SavedIncomplete,
}

impl AiStatus {
    pub fn text(&self, lang: Lang) -> String {
        match self {
            AiStatus::Disabled => pick_owned(
                lang,
                "AI：点击此处打开设置，配置模型与密钥",
                "AI: click here to open settings and configure a model and key",
            ),
            AiStatus::Empty => String::new(),
            AiStatus::Ready => pick_owned(lang, "就绪", "Ready"),
            AiStatus::Thinking => pick_owned(lang, "思考中…", "Thinking…"),
            AiStatus::NoProject => {
                pick_owned(lang, "请先打开文件或项目", "Open a file or project first")
            }
            AiStatus::SavedIncomplete => pick_owned(
                lang,
                "已保存，但端点或密钥仍不完整",
                "Saved, but the endpoint or key is still incomplete",
            ),
        }
    }
}

/// The hosted MCP server's status line, as a value for the same reason as [`AiStatus`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpStatus {
    NotStarted,
    Listening(String),
    Stopped,
    StoppedUnexpectedly,
    BindFailed { addr: String, error: String },
    TokenRotated,
}

impl McpStatus {
    pub fn text(&self, lang: Lang) -> String {
        match self {
            McpStatus::NotStarted => pick_owned(lang, "未启动", "Not started"),
            McpStatus::Listening(endpoint) => pick_owned(
                lang,
                format!("正在监听 {endpoint}"),
                format!("Listening on {endpoint}"),
            ),
            McpStatus::Stopped => pick_owned(lang, "已停止", "Stopped"),
            McpStatus::StoppedUnexpectedly => {
                pick_owned(lang, "服务器意外停止", "Server stopped unexpectedly")
            }
            McpStatus::BindFailed { addr, error } => pick_owned(
                lang,
                format!("无法监听 {addr}：{error}"),
                format!("Cannot listen on {addr}: {error}"),
            ),
            McpStatus::TokenRotated => pick_owned(
                lang,
                "令牌已更换；重启服务器后客户端才会用上新的令牌。",
                "Token rotated; clients pick it up after the server restarts.",
            ),
        }
    }
}

/// GUI-hosted MCP server (S8): the panel model, the bound listener and its thread.
///
/// The values the pane edits live in [`crate::mcp::Settings`] (the same type the egui build
/// uses); this struct adds what a running server needs — the endpoint it bound, the stop
/// flag and the accept loop — plus the port field being typed into.
pub struct McpState {
    /// What the pane edits and `gpui-state.json` remembers.
    pub settings: crate::mcp::Settings,
    pub running: bool,
    /// Endpoint of the running server (the pane prints it while it listens).
    pub endpoint: String,
    pub status: McpStatus,
    /// Digits typed into the port field; applied to `settings.port` on every keystroke.
    pub port_text: String,
    /// Focus handle for the port field (only live while the standard port is unpinned).
    pub port_focus: gpui_kit::FocusHandle,
    /// `随 ReCraft 启动` runs once per launch.
    pub auto_start_tried: bool,
    shutdown: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    join: Option<std::thread::JoinHandle<()>>,
}

/// A full re-analysis running on its own thread with a second connection. The UI
/// keeps its session open; the worker commits through SQLite and the panes reload
/// when the result lands (egui's `AnalysisJob`).
struct AnalysisJob {
    rx: std::sync::mpsc::Receiver<AnalysisOutcome>,
    started: std::time::Instant,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// A Kuna decompilation running off the UI thread.
#[allow(dead_code)]
struct KunaJob {
    /// The anchor that requested it; a result for an anchor the user has left
    /// is simply dropped.
    target: u64,
    rx: std::sync::mpsc::Receiver<Result<PseudoBody, String>>,
}

enum AnalysisOutcome {
    Done {
        functions: usize,
        strings: usize,
        elapsed_ms: f64,
    },
    Cancelled,
    Failed(String),
}

/// The last analysis pass's outcome, kept for the status bar after the running job
/// slot has been drained. A fresh import's analysis can finish before its first frame,
/// so the live job alone cannot guarantee that the user sees any feedback.
#[derive(Clone, Debug, PartialEq)]
pub enum AnalysisNotice {
    Done {
        functions: usize,
        strings: usize,
        elapsed_ms: f64,
    },
    Cancelled,
    Failed(String),
}

/// What started an analysis pass. The worker is the same; only the Output log
/// line differs, so an automatic first pass does not masquerade as a manual re-run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AnalysisTrigger {
    Import,
    Reanalysis,
}

impl McpState {
    /// Apply the persisted settings (or the defaults on a fresh profile) and take the focus
    /// handle the port field needs. `cx` is the workspace context the state is built in.
    fn new(cx: &mut Context<Workspace>, mut settings: crate::mcp::Settings) -> Self {
        // egui's panel does the same: a stored file from before tokens existed must not
        // leave the server without a bearer token.
        if settings.token.trim().is_empty() {
            settings.token = crate::mcp::new_token();
        }
        let port_text = settings.effective_port().to_string();
        Self {
            settings,
            running: false,
            endpoint: String::new(),
            status: McpStatus::NotStarted,
            port_text,
            port_focus: cx.focus_handle(),
            auto_start_tried: false,
            shutdown: None,
            join: None,
        }
    }
}

/// Pseudo-C body of one function: `(address, line)` rows, the quoted literal each
/// string row names, and the pane title.
/// The ReCraft identity a Kuna variable can be renamed through.
#[cfg_attr(not(feature = "kuna"), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
enum PseudoBinding {
    Stack { offset: i64 },
    Local { original: String },
}

/// One variable Kuna printed, with its optional ReCraft identity.
#[cfg_attr(not(feature = "kuna"), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct PseudoSymbol {
    display_name: String,
    /// Index into Kuna's variable list.
    variable: usize,
    binding: Option<PseudoBinding>,
    /// Stable Kuna-native key used when `binding` is `None`.
    native_key: Option<String>,
}

/// One Kuna variable token in byte coordinates inside a raw Kuna row.
#[cfg_attr(not(feature = "kuna"), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct PseudoToken {
    /// 1-based code line = 1-based raw row.
    line: usize,
    byte_start: usize,
    byte_end: usize,
    text: String,
    /// Index into [`PseudoBody::symbols`]; `None` is a data/global label with no
    /// local-variable entry (for example Kuna's `dat_1400183a0`).
    symbol: Option<usize>,
}

#[cfg_attr(not(feature = "kuna"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KunaRenameTarget {
    Local(usize),
    Global,
}

#[cfg_attr(not(feature = "kuna"), allow(dead_code))]
type KunaRowRename = (Vec<(u64, String)>, Vec<PseudoToken>);

#[cfg_attr(not(feature = "kuna"), allow(dead_code))]
#[derive(Clone)]
struct PseudoBody {
    rows: Vec<(u64, String)>,
    literals: Vec<(String, Address)>,
    title: String,
    /// Non-empty for the Kuna backend; the built-in renderer has no bindings.
    symbols: Vec<PseudoSymbol>,
    /// Kuna variable tokens used for instant local renames (empty for built-in).
    tokens: Vec<PseudoToken>,
    /// User-data directives Kuna did not accept (shown as a warning when the
    /// body lands; empty for built-in/placeholder/error bodies).
    rejected: Vec<String>,
}

/// Kuna-only data passed alongside the rendered body to [`sync_pseudo`].
#[derive(Default)]
struct PseudoExtras<'a> {
    kuna_symbols: Option<&'a [PseudoSymbol]>,
    comment_lookup: Option<std::collections::BTreeMap<u64, String>>,
}

/// Cached per-anchor analysis: the pseudo body (rows, literal table, title) and the CFG.
type AnalysisCacheEntry = (
    Rows,
    Vec<(String, Address)>,
    String,
    Arc<crate::graph::GraphData>,
);

pub struct Workspace {
    pub disasm: Entity<DisasmView>,
    pub functions: Rows,
    pub names: Rows,
    /// Last xref list, mirrored into the Xrefs pane (IDA keeps it as a tab).
    pub xrefs: Rows,
    pub xrefs_title: String,
    /// The last `X` / `Ctrl+J` query: re-run after a language switch or an analysis,
    /// because the window title is rendered text ("交叉引用 main").
    xrefs_query: Option<XrefRequest>,
    /// Address-space navigation band (ADR-018 P1).
    pub nav: NavModel,
    /// Strings pane rows (IDA's Strings window: address, length, type, text).
    pub strings_rows: Arc<Vec<StringRow>>,
    /// Address of the selected Strings row, the way egui keys `list_sel`: by
    /// address, so filtering and rebuilding keep the selection on the same item.
    pub strings_selected: Option<u64>,
    /// `Strings → 隐藏表头`: HEADER-segment literals are compiler metadata, not data.
    pub strings_hide_header: bool,
    /// Open "edit string" bar: address and the text being typed.
    pub string_edit: Option<StringEditDraft>,
    /// Focus handle for that bar (the pane tracks it while the draft is open).
    pub string_edit_focus: gpui_kit::FocusHandle,
    pub segments: Rows,
    /// Pseudo-C of the function that owns the current listing anchor.
    /// Pseudo-C and CFG per address: jumping back to a function is common, and the
    /// decompiler is the expensive part of a jump (7–17 ms in debug).
    analysis_cache: std::collections::HashMap<u64, AnalysisCacheEntry>,
    /// Kuna pseudo-C results, keyed by the anchor that produced them.
    kuna_cache: std::collections::HashMap<u64, PseudoBody>,
    kuna_job: Option<KunaJob>,
    /// Experimental Kuna library backend (only compiled with `--features kuna`).
    kuna_backend: bool,
    pub pseudo: Rows,
    pub pseudo_title: String,
    /// Pseudo-C pane (cursor + `/` trailing comment).
    pub pseudo_view: Entity<crate::pseudo::PseudoView>,
    /// Hex dump around the current anchor.
    pub hex: Rows,
    /// CFG of the function that owns the anchor (S6).
    pub graph: Arc<crate::graph::GraphData>,
    /// Graph viewport (pan / zoom), kept here so panes stay stateless.
    pub graph_view: crate::graph::GraphViewState,
    pub imports: Rows,
    /// IDA-style Imports table rows: address, ordinal, name and library.
    pub import_rows: Arc<Vec<ImportRow>>,
    /// Selected IAT slot in the Imports window.
    pub imports_selected: Option<u64>,
    pub exports: Rows,
    /// Rolling action log (the Output pane), bilingual so a switch re-renders it.
    pub log: Arc<Vec<(u64, LogLine)>>,
    /// Status-bar source: the project path or a message (failed follow, open error).
    /// Empty on the no-project workspace; the shell renders that label itself.
    pub status: String,
    /// SQLite `data_version` last seen: a different value means another connection
    /// (MCP server, second GUI, background analysis) committed to the project.
    pub data_version: i64,
    /// Minimum string length in the Strings pane (`Strings → Setup`).
    pub strings_min_len: usize,
    /// Running strings rebuild (a second connection does the work).
    strings_job: Option<std::sync::mpsc::Receiver<Result<usize, String>>>,
    /// Running full re-analysis (`选项 → 重新分析`).
    analysis_job: Option<AnalysisJob>,
    /// Status-bar feedback from the most recent pass; cleared when a new one starts.
    analysis_notice: Option<AnalysisNotice>,
    /// User-defined struct layouts (Structs pane).
    pub structs: Arc<Vec<recraft_core::StructDef>>,
    /// Open struct-creation form (Structs pane).
    pub struct_draft: Option<StructDraft>,
    /// Navigation history (back/forward); `history_ix` points at the current entry.
    pub history: Vec<Address>,
    pub history_ix: usize,
    /// Substring filter per list pane, keyed by `Pane::key()`.
    pub filters: std::collections::HashMap<&'static str, String>,
    /// UI language; pane tab labels read the shared cell so a switch is live.
    pub lang: crate::i18n::Lang,
    /// Shared with every pane: 0 = zh, 1 = en.
    pub lang_cell: std::sync::Arc<std::sync::atomic::AtomicU8>,
    /// Project opened in this session (persisted for the next launch).
    pub last_project: Option<String>,
    /// Start address of the function each project was last viewing, keyed by
    /// [`crate::persist::project_key`]. The Shell writes this map to gpui-state.json.
    pub project_functions: BTreeMap<String, u64>,
    /// Stable key of the open project in `project_functions`; `None` without one.
    project_key: Option<String>,
    /// The current function still has to be written to gpui-state.json.
    pub view_dirty: bool,
    /// GUI-hosted MCP server state.
    pub mcp: McpState,
    /// A pane changed a persisted setting (MCP transport/port/token/…); the shell writes
    /// `gpui-state.json` on the next frame and clears it.
    pub settings_dirty: bool,
    /// Live keyboard-shortcut bindings, shared with the code views and the
    /// shortcut settings window. Missing actions fall back to their defaults.
    pub shortcuts: crate::shortcuts::SharedShortcuts,
    /// Bumped whenever a binding changes so the shell repaints labels and lets
    /// the code views repaint their shortcut hints.
    pub shortcuts_revision: u64,
    /// The MCP launcher pane asked the shell to open the panel's window.
    pub request_mcp_window: bool,
    /// The AI pane's gear / status line asked the shell to open the settings window.
    pub request_ai_window: bool,
    /// AI sidebar (S8).
    pub ai: AiState,
    session: Option<Session>,
    /// What the welcome page asked the shell to do (panes have no shell handle).
    pub pending_request: Option<WelcomeRequest>,
    /// Pane a click asked the shell to raise (panes cannot reach the dock).
    pub focus_request: Option<crate::panes::Pane>,
    /// Selected row of the functions list (the footer shows `行 N / 总数`), as an
    /// index into the rows that pass the list's quick filter. `NO_FUNCTION_ROW`
    /// when the listing anchor is not inside a listed function.
    pub function_cursor: usize,
    /// Recent projects, mirrored from the shell so the welcome page can list them.
    pub recent: Vec<std::path::PathBuf>,
    /// Strings the row walk resolves literals with.
    strings_hint: Vec<ListingString>,
    /// Address the next page starts at; `None` = end of the walk.
    next_start: Option<Address>,
    /// First address of the loaded window (reload after an edit).
    anchor: Address,
}

#[allow(dead_code)]
/// A command the welcome page asks the shell to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WelcomeRequest {
    OpenProject,
    ImportFile,
    OpenRecent(std::path::PathBuf),
}
impl Workspace {
    /// Row source for a list pane, before filtering.
    fn source_rows(&self, key: &str) -> Arc<Vec<(u64, String)>> {
        match key {
            "pane_functions" => self.functions.clone(),
            "pane_names" => self.names.clone(),
            "pane_xrefs" => self.xrefs.clone(),
            "pane_segments" => self.segments.clone(),
            "pane_imports" => self.imports.clone(),
            "pane_exports" => self.exports.clone(),
            _ => Arc::new(Vec::new()),
        }
    }

    /// Unfiltered row count for a pane footer.
    pub fn total_rows(&self, key: &str) -> usize {
        self.source_rows(key).len()
    }

    /// The pane's substring filter.
    pub fn filter_of(&self, key: &str) -> &str {
        self.filters.get(key).map(String::as_str).unwrap_or("")
    }

    /// Set the pane's filter text; the pane re-renders from [`Workspace::rows_for`].
    pub fn set_filter(&mut self, key: &'static str, text: String) {
        if text.is_empty() {
            self.filters.remove(key);
        } else {
            self.filters.insert(key, text);
        }
        if key == "pane_functions" {
            // Filtering changes which visible index is the function under the
            // listing anchor; clearing it must bring the highlight back.
            self.sync_function_cursor();
        }
    }

    /// The visible Functions row for the function that owns `addr`.
    ///
    /// A row is keyed by its function start, so an anchor inside a function still
    /// highlights that function's one row. Matching starts among the visible rows
    /// first also keeps the click path consistent with what the pane drew.
    fn function_row_at(&self, addr: Address) -> Option<usize> {
        let visible = self.rows_for("pane_functions");
        if let Some(index) = visible.iter().position(|(start, _)| *start == addr.0) {
            return Some(index);
        }
        let session = self.session.as_ref()?;
        let functions = session.functions().ok()?;
        let owner = functions
            .iter()
            .find(|function| function.start <= addr && addr < function.end)?;
        visible
            .iter()
            .position(|(start, _)| *start == owner.start.0)
    }

    /// Keep the Functions pane's highlight on the function under the listing
    /// anchor. Navigation and auto-landing change the anchor, not the pane's
    /// last-clicked row, so the cursor must follow every anchor or list change.
    fn sync_function_cursor(&mut self) {
        self.function_cursor = self.function_row_at(self.anchor).unwrap_or(NO_FUNCTION_ROW);
    }

    /// Start address of the function whose body owns the current listing anchor.
    fn current_function(&self) -> Option<u64> {
        let session = self.session.as_ref()?;
        owning_function_start(session, self.anchor.0).map(|addr| addr.0)
    }

    /// Remember the current function for this project. Anchors outside every
    /// function (for example a followed string or data row) do not erase the
    /// project's last function. Returns whether the persisted value changed.
    pub(crate) fn remember_current_function(&mut self) -> bool {
        let Some(key) = self.project_key.clone() else {
            return false;
        };
        let Some(function) = self.current_function() else {
            return false;
        };
        if self.project_functions.get(&key).copied() == Some(function) {
            return false;
        }
        self.project_functions.insert(key, function);
        self.view_dirty = true;
        true
    }

    /// Install freshly read Strings rows: the pane shows them and the listing
    /// walk resolves literals with them.
    fn set_string_rows(&mut self, rows: Vec<StringRow>) {
        self.strings_hint = rows
            .iter()
            .map(|row| ListingString {
                addr: Address(row.addr),
                len: row.len,
                enc: row.enc,
                text: row.text.clone(),
            })
            .collect();
        self.strings_rows = Arc::new(rows);
    }

    /// Whether a project is mounted (used by tests and the close-project path).
    pub fn has_session(&self) -> bool {
        self.session.is_some()
    }

    /// Flattened structs rows: one header per struct, one row per field.
    pub fn struct_rows(&self) -> Arc<Vec<(u64, String)>> {
        let mut rows = Vec::new();
        for def in self.structs.iter() {
            rows.push((
                def.size,
                pick_owned(
                    self.lang,
                    format!("{}  ({} 字节)", def.name, def.size),
                    format!("{}  ({} bytes)", def.name, def.size),
                ),
            ));
            for field in &def.fields {
                rows.push((
                    field.offset,
                    format!("    +0x{:X}  {} {}", field.offset, field.kind, field.name),
                ));
            }
        }
        Arc::new(rows)
    }

    /// Rows a list pane shows: its source rows narrowed by the substring filter.
    pub fn rows_for(&self, key: &str) -> Arc<Vec<(u64, String)>> {
        let source = self.source_rows(key);
        let filter = self.filter_of(key).to_lowercase();
        if filter.is_empty() {
            return source;
        }
        Arc::new(
            source
                .iter()
                .filter(|(_, text)| text.to_lowercase().contains(&filter))
                .cloned()
                .collect(),
        )
    }

    /// Empty workspace (no project): the shell shows the welcome page. No rows are
    /// fabricated here — their cursor would leak into the status bar as a fake address.
    pub fn empty(cx: &mut Context<Self>) -> Self {
        // One read: the MCP settings and the language come from the same state file.
        let saved = crate::persist::load();
        let lang = saved
            .lang
            .as_deref()
            .map(Lang::from_code)
            .unwrap_or_default();
        // The shared cell starts at the persisted choice too: the dock labels read it,
        // so seeding it with the default made a saved English start render Chinese.
        let lang_cell = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(lang.code_u8()));
        let shortcuts =
            crate::shortcuts::shared(crate::shortcuts::Shortcuts::from_saved(&saved.shortcuts));
        let disasm = {
            let cell = lang_cell.clone();
            let shortcuts = shortcuts.clone();
            cx.new(|cx| DisasmView::new(Vec::new(), String::new(), cell, shortcuts, cx))
        };
        // AI settings live in the per-user ai-settings.json (falling back to RECRAFT_AI_*).
        // Reading them here makes the first status line truthful: a configured provider is
        // "Ready" from the start, an unconfigured one points at the settings window.
        let ai_configured = recraft_ai::ProviderSettings::load().enabled;
        Self {
            disasm,
            functions: Arc::new(Vec::new()),
            xrefs: Arc::new(Vec::new()),
            xrefs_title: String::new(),
            xrefs_query: None,
            nav: NavModel::default(),
            names: Arc::new(Vec::new()),
            strings_rows: Arc::new(Vec::new()),
            strings_selected: None,
            strings_hide_header: true,
            string_edit: None,
            string_edit_focus: cx.focus_handle(),
            segments: Arc::new(Vec::new()),
            analysis_cache: std::collections::HashMap::new(),
            kuna_cache: std::collections::HashMap::new(),
            kuna_job: None,
            kuna_backend: default_kuna_backend(),
            pseudo: Arc::new(Vec::new()),
            pseudo_title: String::new(),
            pseudo_view: {
                let cell = lang_cell.clone();
                let shortcuts = shortcuts.clone();
                cx.new(|cx| crate::pseudo::PseudoView::new(cell, shortcuts, cx))
            },
            hex: Arc::new(Vec::new()),
            graph: Arc::new(crate::graph::GraphData::default()),
            graph_view: crate::graph::GraphViewState::default(),
            imports: Arc::new(Vec::new()),
            import_rows: Arc::new(Vec::new()),
            imports_selected: None,
            exports: Arc::new(Vec::new()),
            log: Arc::new(Vec::new()),
            status: String::new(),
            structs: Arc::new(Vec::new()),
            struct_draft: None,
            strings_min_len: recraft_analysis::MIN_STRING_LEN_FLOOR,
            strings_job: None,
            analysis_job: None,
            analysis_notice: None,
            data_version: 0,
            lang,
            lang_cell,
            history: Vec::new(),
            history_ix: 0,
            filters: std::collections::HashMap::new(),
            last_project: None,
            project_functions: saved.last_functions.clone(),
            project_key: None,
            view_dirty: false,
            mcp: McpState::new(cx, saved.mcp.clone().unwrap_or_default()),
            settings_dirty: false,
            shortcuts,
            shortcuts_revision: 0,
            request_mcp_window: false,
            request_ai_window: false,
            ai: AiState {
                messages: Vec::new(),
                chat_scroll: gpui_kit::ScrollHandle::new(),
                input: String::new(),
                busy: false,
                status: if ai_configured {
                    AiStatus::Ready
                } else {
                    AiStatus::Disabled
                },
                configured: ai_configured,
                focus: cx.focus_handle(),
                events: None,
                questions: None,
                streaming: false,
                attach_selection: true,
                thinking: true,
            },
            session: None,
            pending_request: None,
            focus_request: None,
            function_cursor: 0,
            recent: saved.recent.iter().map(std::path::PathBuf::from).collect(),
            strings_hint: Vec::new(),
            next_start: None,
            anchor: Address::ZERO,
        }
    }

    /// Open a project at the function it was last viewing. The lookup lives in
    /// the per-user state file, so each project restores its own function.
    pub fn open(path: &Path, cx: &mut Context<Self>) -> Self {
        let saved_function = crate::persist::load()
            .last_functions
            .get(&crate::persist::project_key(path))
            .copied();
        Self::open_with_last_function(path, saved_function, cx)
    }

    fn open_with_last_function(
        path: &Path,
        saved_function: Option<u64>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut workspace = Self::empty(cx);
        let mut session = match Session::open(path) {
            Ok(session) => session,
            Err(error) => {
                workspace.status = pick_owned(
                    workspace.lang,
                    format!("打开失败：{error}"),
                    format!("Open failed: {error}"),
                );
                return workspace;
            }
        };

        workspace.project_key = Some(crate::persist::project_key(path));
        workspace.set_string_rows(read_strings(&session));
        workspace.functions = Arc::new(function_rows(&session));
        workspace.names = Arc::new(
            session
                .names()
                .unwrap_or_default()
                .into_iter()
                .map(|(addr, name)| (addr.0, name))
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
            let mut import_rows = Vec::new();
            for module in &image.imports {
                for function in &module.functions {
                    let name = function
                        .name
                        .as_deref()
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned);
                    let Some(api) = name
                        .clone()
                        .or_else(|| function.ordinal.map(|ordinal| format!("#{ordinal}")))
                    else {
                        continue;
                    };
                    imports.push((function.iat_va.0, format!("{}!{}", module.name, api)));
                    import_rows.push(ImportRow {
                        address: function.iat_va.0,
                        ordinal: function.ordinal,
                        name,
                        library: module.name.clone(),
                    });
                }
            }
            // IDA lists imports by IAT address, regardless of descriptor order.
            imports.sort_by_key(|(address, _)| *address);
            import_rows.sort_by_key(|row| row.address);
            workspace.imports = Arc::new(imports);
            workspace.imports_selected = import_rows.first().map(|row| row.address);
            workspace.import_rows = Arc::new(import_rows);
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
        workspace.nav = nav_model(&session, &workspace.functions, &workspace.imports);
        workspace.push_log(
            format!("打开 {}", path.display()),
            format!("Opened {}", path.display()),
        );
        // Screenshot hook: open the struct-creation form with a sample row.
        if std::env::var("RECRAFT_GPUI_STRUCT_FORM").is_ok() {
            let mut draft = StructDraft::with_defaults();
            draft.name = "Probe".to_owned();
            draft.field_offset = "8".to_owned();
            draft.field_kind = "ptr".to_owned();
            draft.field_name = "next".to_owned();
            let _ = draft.push_field(workspace.lang);
            workspace.struct_draft = Some(draft);
        }
        // Screenshot hook: prefill the strings filter to show the bar in action.
        if let Ok(filter) = std::env::var("RECRAFT_GPUI_FILTER") {
            workspace.filters.insert("pane_strings", filter);
        }

        let saved_start = saved_function.and_then(|addr| owning_function_start(&session, addr));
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
        .or(saved_start)
        .or_else(|| workspace.functions.first().map(|(addr, _)| Address(*addr)))
        .unwrap_or_else(|| session.entry_point());
        let (items, next) = load_page(&workspace.strings_hint, &mut session, start);
        workspace.next_start = next;
        workspace.anchor = start;
        workspace.hex = Arc::new(hex_rows(&session, start));
        let (body, pseudo_comments, comment_lookup) = {
            #[cfg(feature = "kuna")]
            {
                if workspace.kuna_backend {
                    workspace.kuna_job = Some(start_kuna_job(&session, start, workspace.lang));
                    let placeholder = kuna_placeholder_body(start.0, workspace.lang);
                    (placeholder, std::collections::BTreeMap::new(), None)
                } else {
                    let body = pseudo_for_backend(
                        &mut session,
                        start,
                        workspace.lang,
                        workspace.kuna_backend,
                        &mut workspace.kuna_cache,
                    );
                    let comments = pseudo_comments_for(&session, start, &body.rows);
                    (body, comments, None)
                }
            }
            #[cfg(not(feature = "kuna"))]
            {
                let body = pseudo_for_backend(
                    &mut session,
                    start,
                    workspace.lang,
                    workspace.kuna_backend,
                    &mut workspace.kuna_cache,
                );
                let comments = pseudo_comments_for(&session, start, &body.rows);
                (body, comments, None)
            }
        };
        workspace.pseudo = Arc::new(body.rows.clone());
        workspace.pseudo_title = body.title.clone();
        let kuna_symbols = workspace.kuna_backend.then(|| body.symbols.clone());
        workspace.graph = graph_for(&mut session, start, workspace.lang);
        workspace.structs = Arc::new(session.structs().unwrap_or_default());
        workspace.session = Some(session);
        workspace.data_version = workspace
            .session
            .as_ref()
            .and_then(|session| session.data_version().ok())
            .unwrap_or(0);
        workspace.sync_function_cursor();
        workspace.remember_current_function();
        let status = workspace.status.clone();
        workspace.disasm.update(cx, |disasm, cx| {
            disasm.replace(items, status);
            cx.notify();
        });
        sync_pseudo(
            &workspace.pseudo_view,
            workspace.pseudo.clone(),
            pseudo_comments,
            body.literals.clone(),
            workspace.pseudo_title.clone(),
            PseudoExtras {
                kuna_symbols: kuna_symbols.as_deref(),
                comment_lookup,
            },
            cx,
        );
        // Screenshot hook: open on the decompile tab with the local declarations
        // already collapsed, to capture the folded state without a key press.
        if std::env::var("RECRAFT_GPUI_COLLAPSE_DECLS").is_ok() {
            workspace.pseudo_view.update(cx, |view, cx| {
                view.set_local_declarations_collapsed(true, cx);
            });
        }
        // Screenshot hook: also show a folded if/loop statement on the decompile
        // tab (keyword + "...") next to the regular listing.
        if std::env::var("RECRAFT_GPUI_COLLAPSE_STATEMENT").is_ok() {
            workspace.pseudo_view.update(cx, |view, cx| {
                view.collapse_first_statement_for_screenshot(cx);
            });
        }
        // Screenshot hook: show the cross-reference window for the first row.
        if std::env::var("RECRAFT_GPUI_XREF").is_ok() {
            workspace.show_xrefs(
                XrefRequest {
                    addr: start,
                    incoming: true,
                    origin: XrefOrigin::Listing,
                    anchor: Some(XrefAnchor::Instruction(start)),
                    name: None,
                    local: None,
                },
                cx,
            );
            // The window is an overlay of the listing, so a restored layout that
            // opens on the decompile tab would hide it: raise the listing too.
            workspace.focus_request = Some(crate::panes::Pane::View);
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

    /// Prepend the page before the first loaded row when the listing scrolls up.
    ///
    /// A jump loads a page with the target as its first row, so scrolling up at
    /// that point has nowhere to go unless the earlier rows are loaded too.
    pub fn extend_up(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let Some(first) = self.disasm.read(cx).first_addr() else {
            return;
        };
        let hints = ListingHints {
            strings: &self.strings_hint,
            literals: &[],
        };
        let Some(target) = session
            .step_listing(first, -(EARLIER_ROWS as i32), hints)
            .ok()
            .flatten()
        else {
            return;
        };
        if target >= first {
            return;
        }
        let items: Vec<Item> = session
            .listing_rows(target, EARLIER_ROWS, hints)
            .map(|lines| disasm::items_from_lines(&lines))
            .unwrap_or_default()
            .into_iter()
            .take_while(|item| item.addr < first)
            .collect();
        if items.is_empty() {
            return;
        }
        self.disasm.update(cx, |disasm, cx| {
            disasm.prepend(items);
            cx.notify();
        });
    }

    /// Start the GUI-hosted MCP server on the pane's bind address.
    ///
    /// The port is bound here, not inside the worker, so "port already in use" is reported at
    /// the button that asked for it. Like the egui build's host, the server starts with an
    /// empty registry — it is not tied to the open project; a client calls `open_program`.
    pub fn mcp_start(&mut self, cx: &mut Context<Self>) {
        if self.mcp.running {
            return;
        }
        if self.mcp.settings.token.trim().is_empty() {
            self.mcp.settings.token = crate::mcp::new_token();
        }
        let settings = self.mcp.settings.clone();
        let bind = settings.bind_address();
        let listener = match std::net::TcpListener::bind(&bind) {
            Ok(listener) => listener,
            Err(error) => {
                self.mcp.status = McpStatus::BindFailed {
                    addr: bind.clone(),
                    error: error.to_string(),
                };
                self.push_log(
                    format!("MCP 服务器启动失败：{bind}：{error}"),
                    format!("MCP server failed to start: {bind}: {error}"),
                );
                cx.notify();
                return;
            }
        };
        let token = settings.token.trim().to_owned();
        let write = !settings.read_only;
        let allowed_dirs: Vec<std::path::PathBuf> = settings
            .allow_dirs
            .iter()
            .filter(|dir| !dir.trim().is_empty())
            .map(std::path::PathBuf::from)
            .collect();
        let endpoint = settings.endpoint();
        let shutdown = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.mcp.shutdown = Some(shutdown.clone());
        self.mcp.join = Some(std::thread::spawn(move || {
            // Everything the pane could report lives in the window; if this thread dies with
            // an error there is nobody left to read it, so leave the same stderr breadcrumb
            // the CLI prints.
            if let Err(error) = recraft_mcp::serve_http_listener_until_with_dirs(
                listener,
                None,
                &token,
                write,
                &allowed_dirs,
                shutdown,
            ) {
                eprintln!("[mcp] {error}");
            }
        }));
        self.mcp.running = true;
        self.mcp.endpoint = endpoint.clone();
        self.mcp.status = McpStatus::Listening(endpoint.clone());
        self.push_log(
            format!("MCP 服务器启动 {endpoint}"),
            format!("MCP server started {endpoint}"),
        );
        cx.notify();
    }

    /// Stop accepting new MCP connections and wait for the accept loop to return, so a
    /// restart on the same port cannot race the old listener (in-flight connections finish
    /// on their own).
    pub fn mcp_stop(&mut self, cx: &mut Context<Self>) {
        if let Some(flag) = self.mcp.shutdown.take() {
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(join) = self.mcp.join.take() {
            let _ = join.join();
        }
        self.mcp.running = false;
        self.mcp.endpoint.clear();
        self.mcp.status = McpStatus::Stopped;
        self.push_log("MCP 服务器停止".to_owned(), "MCP server stopped".to_owned());
        cx.notify();
    }

    /// A server that stopped on its own (the accept loop died) must not leave the pane
    /// showing "running" for the rest of the session.
    pub fn poll_mcp_server(&mut self, cx: &mut Context<Self>) {
        if !self.mcp.running {
            return;
        }
        let stopped = self
            .mcp
            .join
            .as_ref()
            .is_some_and(std::thread::JoinHandle::is_finished);
        if !stopped {
            return;
        }
        if let Some(join) = self.mcp.join.take() {
            let _ = join.join();
        }
        self.mcp.running = false;
        self.mcp.endpoint.clear();
        self.mcp.status = McpStatus::StoppedUnexpectedly;
        self.push_log(
            "MCP 服务器意外停止".to_owned(),
            "MCP server stopped unexpectedly".to_owned(),
        );
        cx.notify();
    }

    /// Start the server at launch when the pane was left with "start with ReCraft" on.
    pub fn maybe_auto_start_mcp(&mut self, cx: &mut Context<Self>) {
        if self.mcp.auto_start_tried || !self.mcp.settings.auto_start || cfg!(test) {
            return;
        }
        self.mcp.auto_start_tried = true;
        self.mcp_start(cx);
    }

    /// Pin or unpin the standard port; the field text follows the effective port.
    pub fn mcp_set_standard_port(&mut self, pinned: bool, cx: &mut Context<Self>) {
        if self.mcp.settings.standard_port == pinned {
            return;
        }
        self.mcp.settings.standard_port = pinned;
        if pinned {
            self.mcp.settings.port = crate::mcp::STANDARD_PORT;
        }
        self.mcp.port_text = self.mcp.settings.effective_port().to_string();
        self.mark_settings_dirty(cx);
    }

    /// Replace the port field with committed text: digits only, five at most, and the
    /// value applies at once. IME commits land here from the MCP window's text handler.
    pub fn mcp_set_port_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.mcp.settings.standard_port {
            return;
        }
        self.mcp.port_text = crate::port_input::sanitize_port_text(text);
        // egui's `DragValue::range(1..=65535)` clamps a typed value; 0 stays "the default".
        let value = self.mcp.port_text.trim().parse::<u32>().unwrap_or(0);
        let port = u16::try_from(value).unwrap_or(u16::MAX);
        self.mcp.settings.port = port;
        self.mark_settings_dirty(cx);
    }

    /// Pick the transport the printed client entry describes (the host itself is always HTTP;
    /// the choice only decides what an stdio client is told to run).
    pub fn mcp_set_transport(&mut self, transport: crate::mcp::Transport, cx: &mut Context<Self>) {
        if self.mcp.settings.transport == transport {
            return;
        }
        self.mcp.settings.transport = transport;
        self.mark_settings_dirty(cx);
    }

    /// "Start with ReCraft" (the next launch, like egui's checkbox).
    pub fn mcp_set_auto_start(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.mcp.settings.auto_start == on {
            return;
        }
        self.mcp.settings.auto_start = on;
        self.mark_settings_dirty(cx);
    }

    /// Toggle read-only mode. It is off by default (the journaled write tools are enabled);
    /// turning it on takes effect on the next start because the running server read the switch
    /// when its state was built.
    pub fn mcp_set_read_only(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.mcp.settings.read_only == on {
            return;
        }
        self.mcp.settings.read_only = on;
        self.push_log(
            "MCP 只读模式已更新（下次启动生效）".to_owned(),
            "MCP read-only mode updated (applies on the next start)".to_owned(),
        );
        self.mark_settings_dirty(cx);
    }

    /// Restrict instance tools to `dir` (and the per-user projects folder), taking effect on
    /// the next start. An empty list keeps the default unrestricted access.
    pub fn mcp_add_allowed_dir(&mut self, dir: std::path::PathBuf, cx: &mut Context<Self>) {
        let text = dir.to_string_lossy().into_owned();
        if text.trim().is_empty() || self.mcp.settings.allow_dirs.contains(&text) {
            return;
        }
        self.mcp.settings.allow_dirs.push(text);
        self.push_log(
            "MCP 目录限制已更新（下次启动生效）".to_owned(),
            "MCP directory restriction updated (applies on the next start)".to_owned(),
        );
        self.mark_settings_dirty(cx);
    }

    /// Remove the directory restriction so instance tools can use any accessible path again.
    pub fn mcp_clear_allowed_dirs(&mut self, cx: &mut Context<Self>) {
        if self.mcp.settings.allow_dirs.is_empty() {
            return;
        }
        self.mcp.settings.allow_dirs.clear();
        self.push_log(
            "MCP 目录限制已取消（下次启动生效）".to_owned(),
            "MCP directory restriction cleared (applies on the next start)".to_owned(),
        );
        self.mark_settings_dirty(cx);
    }

    /// Rotate the bearer token. A running server keeps the token it started with; say so
    /// instead of letting the pane imply the old clients still work.
    pub fn mcp_new_token(&mut self, cx: &mut Context<Self>) {
        self.mcp.settings.token = crate::mcp::new_token();
        if self.mcp.running {
            self.mcp.status = McpStatus::TokenRotated;
        }
        self.push_log("MCP 令牌已更换".to_owned(), "MCP token rotated".to_owned());
        self.mark_settings_dirty(cx);
    }

    /// The `opencode.json` entry for the pane's current settings (client order preserved).
    pub fn mcp_config_json(&self) -> String {
        self.mcp.settings.config_json(&crate::mcp::cli_path())
    }

    /// The `opencode mcp add …` command that writes the same entry.
    pub fn mcp_opencode_command(&self) -> String {
        self.mcp.settings.opencode_command(&crate::mcp::cli_path())
    }

    /// Write a persisted-setting change: the shell flushes `gpui-state.json` next frame.
    fn mark_settings_dirty(&mut self, cx: &mut Context<Self>) {
        self.settings_dirty = true;
        cx.notify();
    }

    /// A shortcut binding was added, removed or reset: persist the state and
    /// make every view repaint the key labels it shows.
    pub fn shortcuts_changed(&mut self, cx: &mut Context<Self>) {
        self.shortcuts_revision = self.shortcuts_revision.wrapping_add(1);
        self.settings_dirty = true;
        cx.notify();
    }

    /// Move the MCP panel state (including a running accept loop) into a caller that will hand
    /// it to a replacement workspace. The panel is installation-wide, exactly like egui's: it
    /// survives switching projects, so the old workspace must not take the server down with it.
    pub fn take_mcp(&mut self, cx: &mut Context<Self>) -> McpState {
        let fresh = McpState::new(cx, self.mcp.settings.clone());
        std::mem::replace(&mut self.mcp, fresh)
    }

    /// Adopt the MCP state carried over by [`Workspace::take_mcp`].
    pub fn adopt_mcp(&mut self, state: McpState, cx: &mut Context<Self>) {
        self.mcp = state;
        // The carried settings may include edits that were not flushed yet.
        self.settings_dirty = true;
        cx.notify();
    }

    /// Send the AI input to the agent worker. Returns whether the question was sent.
    /// A refused ask (busy, empty, no project, no provider) leaves the draft in place
    /// and says why.
    pub fn ai_ask(&mut self, cx: &mut Context<Self>) -> bool {
        if self.ai.busy {
            return false;
        }
        let selection = self.selection_for_ai(cx);
        let question = ai_prompt(
            self.ai.input.trim(),
            selection.as_deref(),
            self.ai.attach_selection,
            self.lang,
        );
        if question.is_empty() {
            return false;
        }
        let Some(project) = self.last_project.clone().map(std::path::PathBuf::from) else {
            self.ai.status = AiStatus::NoProject;
            cx.notify();
            return false;
        };
        if !self.ai.configured {
            // Do not hand the question to the placeholder provider: the old error
            // ("this provider does not support tool calls") blamed a feature instead of
            // the missing setup. The pane shows the way into the settings window.
            if self.ai.status != AiStatus::SavedIncomplete {
                self.ai.status = AiStatus::Disabled;
            }
            cx.notify();
            return false;
        }
        self.ai.input.clear();
        self.ai.messages.push(AiMessage {
            role: AiRole::User,
            text: question.clone(),
            open: false,
        });
        // A question the user just sent is always brought into view, even when
        // they had scrolled up to read older history first.
        self.ai.chat_scroll.scroll_to_bottom();
        self.ai.busy = true;
        self.ai.status = AiStatus::Thinking;
        // A persistent worker keeps the conversation history across questions.
        let question_tx = match &self.ai.questions {
            Some(tx) => tx.clone(),
            None => {
                let (question_tx, question_rx) = std::sync::mpsc::channel::<AiQuestion>();
                let (tx, rx) = std::sync::mpsc::channel::<AiEvent>();
                self.ai.events = Some(rx);
                crate::workspace::spawn_ai_worker(project.clone(), question_rx, tx, self.lang);
                self.ai.questions = Some(question_tx.clone());
                question_tx
            }
        };
        let _ = question_tx.send(AiQuestion {
            text: question,
            thinking: self.ai.thinking,
        });
        cx.notify();
        true
    }

    /// Expand or fold one thinking block (the panel's header click).
    pub fn ai_toggle_thinking(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(message) = self
            .ai
            .messages
            .get_mut(index)
            .filter(|message| message.role == AiRole::Thinking)
        {
            message.open = !message.open;
            cx.notify();
        }
    }

    /// Drain agent events into the message list (called every frame by the shell).
    pub fn poll_ai(&mut self, cx: &mut Context<Self>) {
        let Some(rx) = self.ai.events.take() else {
            return;
        };
        let mut finished = false;
        let mut changed = false;
        let mut connected = true;
        let mut failed = false;
        loop {
            match rx.try_recv() {
                Ok(event) => {
                    changed = true;
                    if matches!(&event, AiEvent::Error(_)) {
                        failed = true;
                    }
                    if apply_ai_event(&mut self.ai.messages, &mut self.ai.streaming, event) {
                        finished = true;
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    finished = true;
                    connected = false;
                    self.ai.streaming = false;
                    // The worker thread is gone; the next question starts a fresh one.
                    self.ai.questions = None;
                    break;
                }
            }
        }
        if connected {
            // The worker deliberately outlives one answer: keep its event channel open so
            // follow-up questions still reach the transcript with the history intact.
            self.ai.events = Some(rx);
        }
        if failed {
            // The worker re-reads the provider settings for every question, so an error
            // can mean the provider was disabled after this window's snapshot was taken.
            // Follow the file again instead of leaving a stale Ready / setup prompt.
            self.ai.configured = recraft_ai::ProviderSettings::load().enabled;
        }
        if finished {
            self.ai.busy = false;
            // Only a configured provider is "Ready"; an error from the placeholder (or a
            // question deleted while busy) must not turn the setup hint into "Ready".
            self.ai.status = if self.ai.configured {
                AiStatus::Ready
            } else {
                AiStatus::Disabled
            };
        }
        if changed || finished {
            cx.notify();
        }
    }

    /// Append one line to the Output pane (capped at 500 lines). Both languages are
    /// stored: the pane picks by the active one, so a switch re-renders the log.
    pub fn push_log(&mut self, zh: impl Into<String>, en: impl Into<String>) {
        let mut rows: Vec<(u64, LogLine)> = (*self.log).clone();
        let ix = rows.len() as u64;
        rows.push((ix, LogLine::new(zh, en)));
        if rows.len() > 500 {
            rows.remove(0);
        }
        self.log = Arc::new(rows);
    }

    /// The log as rows for the Output pane, in `lang`.
    pub fn log_rows(&self, lang: Lang) -> Arc<Vec<(u64, String)>> {
        Arc::new(
            self.log
                .iter()
                .map(|(index, line)| (*index, line.text(lang)))
                .collect(),
        )
    }

    /// Drain the listing view's commands and execute them against the session.
    pub fn handle_commands(&mut self, cx: &mut Context<Self>) {
        let pseudo_commands = self.pseudo_view.update(cx, |view, _| view.take_commands());
        let kuna_backend = self.kuna_backend;
        for command in pseudo_commands {
            match command {
                crate::pseudo::Command::VarName(addr, offset, name) => {
                    if kuna_backend {
                        self.push_log(
                            "Kuna 视图不支持 var_XX 槽位改名；请用 N 改名或切回内置后端",
                            "The Kuna view does not use var_XX slots; use N or switch back to the built-in backend",
                        );
                        continue;
                    }
                    let func = self.session.as_ref().and_then(|session| {
                        session.functions().ok().and_then(|functions| {
                            functions
                                .into_iter()
                                .find(|function| {
                                    addr.0 >= function.start.0 && addr.0 < function.end.0
                                })
                                .map(|function| function.start)
                        })
                    });
                    if let Some(func) = func {
                        self.push_log(
                            format!("栈变量 var_{offset:X} 改名"),
                            format!("Renamed stack slot var_{offset:X}"),
                        );
                        self.edit(
                            cx,
                            recraft_core::Command::RenameVar {
                                func,
                                offset,
                                name: if name.is_empty() { None } else { Some(name) },
                            },
                        );
                    }
                }
                crate::pseudo::Command::RenameVariable { addr, from, to } => {
                    #[cfg(feature = "kuna")]
                    if kuna_backend {
                        self.rename_kuna_variable(addr, &from, &to, cx);
                        continue;
                    }
                    let Some(session) = self.session.as_ref() else {
                        continue;
                    };
                    let func = session.functions().ok().and_then(|functions| {
                        functions
                            .into_iter()
                            .find(|function| addr.0 >= function.start.0 && addr.0 < function.end.0)
                            .map(|function| function.start)
                    });
                    let Some(func) = func else {
                        continue;
                    };
                    let name = (!to.is_empty()).then(|| to.clone());
                    let stack_names = session.var_names(func).unwrap_or_default();
                    let stack_offset = stack_names
                        .iter()
                        .find(|(_, current)| **current == from)
                        .map(|(offset, _)| *offset)
                        .or_else(|| parse_var_slot_token(&from));
                    if let Some(offset) = stack_offset {
                        if name.as_deref() == stack_names.get(&offset).map(String::as_str) {
                            continue;
                        }
                        self.push_log(
                            format!("变量 {from} 改名为 {to}"),
                            format!("Renamed variable {from} to {to}"),
                        );
                        self.edit(cx, recraft_core::Command::RenameVar { func, offset, name });
                    } else {
                        let local_names = session.local_var_names(func).unwrap_or_default();
                        let original = local_names
                            .iter()
                            .find(|(_, current)| **current == from)
                            .map(|(original, _)| original.clone())
                            .or_else(|| local_names.contains_key(&from).then(|| from.clone()))
                            .unwrap_or_else(|| from.clone());
                        let current = local_names
                            .get(&original)
                            .cloned()
                            .unwrap_or_else(|| original.clone());
                        if name.as_deref().unwrap_or(&original) == current {
                            continue;
                        }
                        self.push_log(
                            format!("变量 {from} 改名为 {to}"),
                            format!("Renamed variable {from} to {to}"),
                        );
                        self.edit(
                            cx,
                            recraft_core::Command::RenameLocalVar {
                                func,
                                original,
                                name,
                            },
                        );
                    }
                }
                crate::pseudo::Command::Trailing(addr, text) => {
                    #[cfg(feature = "kuna")]
                    if kuna_backend {
                        self.edit_kuna_comment(cx, addr, text);
                        continue;
                    }
                    self.push_log(
                        format!("行尾注释 {:016X}", addr.0),
                        format!("Trailing comment {:016X}", addr.0),
                    );
                    self.edit(
                        cx,
                        recraft_core::Command::SetComment {
                            addr,
                            kind: recraft_core::CommentKind::Pseudo,
                            text: if text.is_empty() { None } else { Some(text) },
                        },
                    );
                }
                crate::pseudo::Command::FocusListing => {
                    self.focus_request = Some(crate::panes::Pane::View);
                    cx.notify();
                }
                crate::pseudo::Command::XrefsTo { target, anchor } => {
                    self.open_pseudo_xrefs(target, anchor, cx);
                }
                crate::pseudo::Command::XrefsFrom(addr) => {
                    self.push_log(
                        format!("引用出去 {:016X}", addr.0),
                        format!("References out {:016X}", addr.0),
                    );
                    self.show_xrefs(
                        XrefRequest {
                            addr,
                            incoming: false,
                            origin: XrefOrigin::Decompile,
                            anchor: self.statement_anchor(addr),
                            name: None,
                            local: None,
                        },
                        cx,
                    );
                    self.focus_request = Some(crate::panes::Pane::Pseudo);
                    cx.notify();
                }
                crate::pseudo::Command::XrefFollow(addr) => {
                    self.push_log(
                        format!("跳转到 {:016X}", addr.0),
                        format!("Jump to {:016X}", addr.0),
                    );
                    self.follow_decompiled(addr, cx);
                }
                crate::pseudo::Command::FollowXrefRow { addr, row } => {
                    self.push_log(
                        format!("跳转到 {:016X}", addr.0),
                        format!("Jump to {:016X}", addr.0),
                    );
                    self.follow_decompiled_row(addr, row, cx);
                    cx.notify();
                }
                crate::pseudo::Command::Follow(addr) => {
                    self.jump_to(addr, cx);
                    self.focus_request = Some(crate::panes::Pane::View);
                    cx.notify();
                }
            }
        }
        let commands = self.disasm.update(cx, |disasm, _| disasm.take_commands());
        for command in commands {
            match command {
                Command::XrefsTo(addr) => {
                    self.push_log(
                        format!("交叉引用 {:016X}", addr.0),
                        format!("Cross references {:016X}", addr.0),
                    );
                    self.show_xrefs(
                        XrefRequest {
                            addr,
                            incoming: true,
                            origin: XrefOrigin::Listing,
                            anchor: Some(XrefAnchor::Instruction(addr)),
                            name: None,
                            local: None,
                        },
                        cx,
                    );
                }
                Command::XrefsFrom(addr) => {
                    self.push_log(
                        format!("引用出去 {:016X}", addr.0),
                        format!("References out {:016X}", addr.0),
                    );
                    self.show_xrefs(
                        XrefRequest {
                            addr,
                            incoming: false,
                            origin: XrefOrigin::Listing,
                            anchor: Some(XrefAnchor::Instruction(addr)),
                            name: None,
                            local: None,
                        },
                        cx,
                    );
                }
                Command::Back => self.back(cx),
                Command::Forward => self.forward(cx),
                Command::FollowOperand(addr) => self.follow_operand(addr, cx),
                Command::RequestPrototype(addr) => {
                    let text = self
                        .session
                        .as_ref()
                        .and_then(|session| session.prototype_at(addr).ok().flatten())
                        .unwrap_or_default();
                    self.disasm.update(cx, |disasm, cx| {
                        disasm.open_prompt(crate::disasm::PromptKind::Prototype, addr, text);
                        cx.notify();
                    });
                }
                Command::Prototype(addr, text) => {
                    self.push_log(
                        format!("原型 {:016X}", addr.0),
                        format!("Prototype {:016X}", addr.0),
                    );
                    self.edit(
                        cx,
                        recraft_core::Command::SetPrototype {
                            addr,
                            text: if text.is_empty() { None } else { Some(text) },
                        },
                    );
                }
                Command::DefineFunction(start, end) => {
                    self.push_log(
                        format!("定义函数 {:016X}..{:016X}", start.0, end.0),
                        format!("Defined function {:016X}..{:016X}", start.0, end.0),
                    );
                    self.edit(cx, recraft_core::Command::DefineFunc { start, end });
                }
                Command::UndefineFunction(start) => {
                    self.push_log(
                        format!("取消函数 {:016X}", start.0),
                        format!("Undefined function {:016X}", start.0),
                    );
                    self.edit(cx, recraft_core::Command::UndefineFunc { start });
                }
                Command::MarkString { start, last } => self.mark_as_string(start, last, cx),
                Command::TogglePseudo => {
                    crate::shell::keylog("workspace-toggle-pseudo");
                    self.focus_request = Some(crate::panes::Pane::Pseudo);
                    cx.notify();
                }
                Command::Undefine { first, last } => {
                    self.undefine_items(first, last, cx);
                }
                Command::SetKind(addr, kind) => {
                    self.push_log(
                        format!("标记 {:016X}", addr.0),
                        format!("Marked {:016X}", addr.0),
                    );
                    self.edit(
                        cx,
                        recraft_core::Command::SetCodeData {
                            range: recraft_common::AddressRange::new(
                                addr,
                                recraft_common::Address::new(addr.0 + 1),
                            ),
                            kind,
                        },
                    );
                }
                Command::Undo => self.undo(cx),
                Command::Redo => self.redo(cx),
                Command::Follow(addr) => {
                    self.push_log(
                        format!("跳转到 {:016X}", addr.0),
                        format!("Jump to {:016X}", addr.0),
                    );
                    // A reference followed from the decompile view's X window
                    // returns there (IDA keeps the pseudocode in front); only a
                    // target with no pseudo-C row (data) stays in the listing.
                    let origin = self
                        .xrefs_query
                        .as_ref()
                        .map_or(XrefOrigin::Listing, |query| query.origin);
                    match origin {
                        XrefOrigin::Decompile => self.follow_decompiled(addr, cx),
                        XrefOrigin::Listing => self.jump_to(addr, cx),
                    }
                }
                Command::FollowPseudoRow { addr, row } => {
                    self.push_log(
                        format!("跳转到 {:016X}", addr.0),
                        format!("Jump to {:016X}", addr.0),
                    );
                    self.follow_decompiled_row(addr, row, cx);
                }
                Command::Goto(addr) => {
                    self.push_log(
                        format!("跳转到 {:016X}", addr.0),
                        format!("Jump to {:016X}", addr.0),
                    );
                    self.jump_to(addr, cx);
                }
                Command::Rename(addr, name) => {
                    self.push_log(
                        format!("改名 {:016X} → {name}", addr.0),
                        format!("Renamed {:016X} → {name}", addr.0),
                    );
                    self.edit(
                        cx,
                        recraft_core::Command::Rename {
                            addr,
                            name: Some(name),
                        },
                    );
                }
                Command::Comment(addr, text) => {
                    self.push_log(
                        format!("注释 {:016X}", addr.0),
                        format!("Comment {:016X}", addr.0),
                    );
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
                let status = pick_owned(
                    self.lang,
                    format!("命令失败：{error}"),
                    format!("Command failed: {error}"),
                );
                self.disasm.update(cx, |disasm, cx| {
                    disasm.replace(Vec::new(), status);
                    cx.notify();
                });
                return;
            }
            // A rename changes both the name and the function list.
            self.functions = Arc::new(function_rows(session));
            self.names = Arc::new(
                session
                    .names()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(addr, name)| (addr.0, name))
                    .collect(),
            );
            self.structs = Arc::new(session.structs().unwrap_or_default());
            // A rename/comment/prototype change alters re-injected Kuna
            // directives for other functions too; never hand out a stale body.
            self.kuna_cache.clear();
        }
        self.reload(cx);
    }

    /// Reload when another connection committed to the project (`PRAGMA data_version`).
    pub fn check_external_changes(&mut self, cx: &mut Context<Self>) {
        let version = {
            let Some(session) = self.session.as_ref() else {
                return;
            };
            match session.data_version() {
                Ok(version) => version,
                Err(_) => return,
            }
        };
        if version == self.data_version {
            return;
        }
        self.data_version = version;
        self.push_log(
            "检测到外部改动，已重新载入".to_owned(),
            "External change detected, reloaded".to_owned(),
        );
        self.refresh_after_edit(cx);
    }
    /// egui's "新对话": drop the transcript and restart the worker (fresh history).
    pub fn ai_new_chat(&mut self, cx: &mut Context<Self>) {
        self.ai.messages.clear();
        self.ai.chat_scroll.scroll_to_bottom();
        // A cleared transcript is only "empty" when a provider is configured; without
        // one the sidebar must keep pointing at the settings window.
        self.ai.status = if self.ai.configured {
            AiStatus::Empty
        } else {
            AiStatus::Disabled
        };
        self.ai.busy = false;
        self.ai.events = None;
        self.ai.questions = None;
        self.ai.streaming = false;
        cx.notify();
    }

    /// egui's "分析" button: ask the built-in analysis question about the cursor.
    pub fn ai_analyze(&mut self, cx: &mut Context<Self>) {
        let draft = self.ai.input.clone();
        self.ai.input = pick_owned(
            self.lang,
            "分析当前光标处的内容，说明它做什么、关键分支与可疑之处。".to_owned(),
            "Analyze what is at the cursor: what it does, its key branches and anything suspicious."
                .to_owned(),
        );
        if !self.ai_ask(cx) {
            // A refused ask (no project / no provider / busy) must not replace what the
            // user had already typed with the canned analysis question.
            self.ai.input = draft;
        }
    }

    /// Left status-bar text: the project path / last message, or the no-project label.
    /// Computed at render time so it follows a language switch; a failed open keeps
    /// its error message even though no session was mounted.
    pub fn status_text(&self, lang: Lang) -> String {
        if self.session.is_none() && self.status.is_empty() {
            pick_owned(lang, "未打开工程", "No project open")
        } else {
            self.status.clone()
        }
    }

    /// Status-bar right side: the cursor row plus the hex-view sync hint (IDA parity).
    /// With no project there is no listing cursor to report; the demo rows used to
    /// leak a fabricated address into this slot.
    pub fn cursor_status(&self, cx: &gpui_kit::App) -> String {
        if self.session.is_none() {
            return String::new();
        }
        let row = self.disasm.read(cx).cursor_row_text();
        let mut parts = row.splitn(2, char::is_whitespace);
        let Some(address) = parts.next() else {
            return String::new();
        };
        // Address plus a short instruction. Longer text drew the hex pane over the
        // status bar, so the code is clipped before it reaches the layout.
        let full = parts.next().unwrap_or_default().trim();
        let mut code: String = full.chars().take(20).collect();
        if full.chars().count() > 20 {
            // Cut on a token boundary so the status never ends mid-instruction.
            if let Some(space) = code.rfind(char::is_whitespace) {
                code.truncate(space);
            }
            code.push('…');
        }
        let sync = pick_owned(
            self.lang,
            "与十六进制视图同步".to_owned(),
            "synced with the hex view".to_owned(),
        );
        if code.is_empty() {
            format!("{address}  ·  {sync}")
        } else {
            format!("{address}: {code}  ·  {sync}")
        }
    }
    /// The listing text attached to a question (cursor row, or nothing).
    fn selection_for_ai(&self, cx: &Context<Self>) -> Option<String> {
        let view = self.disasm.read(cx).cursor_row_text();
        if view.is_empty() { None } else { Some(view) }
    }
    /// Save the struct form into the session (`Command::DefineStruct`).
    pub fn save_struct_form(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.struct_draft.clone() else {
            return;
        };
        let def = match draft.build(self.lang) {
            Ok(def) => def,
            Err(error) => {
                self.push_log(
                    format!("结构体未保存：{error}"),
                    format!("Struct not saved: {error}"),
                );
                cx.notify();
                return;
            }
        };
        self.struct_draft = None;
        self.push_log(
            format!("定义结构体 {}", def.name),
            format!("Defined struct {}", def.name),
        );
        self.edit(cx, recraft_core::Command::DefineStruct { def });
    }
    /// Re-extract the string table with `min_len` on a worker thread, then reload.
    pub fn rebuild_strings(&mut self, min_len: usize, cx: &mut Context<Self>) {
        if self.strings_job.is_some() {
            return;
        }
        let Some(project) = self.last_project.clone().map(std::path::PathBuf::from) else {
            self.push_log(
                "先打开一个工程".to_owned(),
                "Open a project first".to_owned(),
            );
            cx.notify();
            return;
        };
        let min_len = recraft_analysis::clamp_min_string_len(min_len);
        self.strings_min_len = min_len;
        self.push_log(
            format!("重建字符串（最小长度 {min_len}）…"),
            format!("Rebuilding strings (min length {min_len})…"),
        );
        let (tx, rx) = std::sync::mpsc::channel();
        self.strings_job = Some(rx);
        std::thread::spawn(move || {
            let outcome = (|| -> Result<usize, String> {
                let mut session = Session::open(&project).map_err(|e| e.to_string())?;
                let strings = recraft_analysis::extract_strings(&mut session, min_len, 200_000)
                    .map_err(|e| e.to_string())?;
                recraft_analysis::persist_strings(&mut session, &strings)
                    .map_err(|e| e.to_string())?;
                recraft_analysis::set_string_min_len(&mut session, min_len)
                    .map_err(|e| e.to_string())?;
                Ok(strings.len())
            })();
            let _ = tx.send(outcome);
        });
        cx.notify();
    }

    /// Drain the strings worker (called every frame by the shell).
    pub fn poll_strings_job(&mut self, cx: &mut Context<Self>) {
        let Some(rx) = self.strings_job.take() else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(count)) => {
                self.push_log(
                    format!("重建完成：{count} 条字符串"),
                    format!("Rebuilt {count} strings"),
                );
                let rows = match self.session.as_ref() {
                    Some(session) => read_strings(session),
                    None => Vec::new(),
                };
                self.set_string_rows(rows);
                cx.notify();
            }
            Ok(Err(error)) => {
                self.push_log(
                    format!("重建失败：{error}"),
                    format!("Rebuild failed: {error}"),
                );
                cx.notify();
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                self.strings_job = Some(rx);
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {}
        }
    }

    /// `选项 → 重新分析`: re-run analysis on a second connection (the UI keeps its own
    /// session open), then refresh every snapshot analysis can change.
    pub fn start_analysis(&mut self, cx: &mut Context<Self>) {
        self.start_analysis_with(AnalysisTrigger::Reanalysis, cx);
    }

    /// The automatic first pass after importing a binary (or re-picking a binary
    /// whose sibling project still has no analysis data).
    pub fn start_import_analysis(&mut self, cx: &mut Context<Self>) {
        self.start_analysis_with(AnalysisTrigger::Import, cx);
    }

    fn start_analysis_with(&mut self, trigger: AnalysisTrigger, cx: &mut Context<Self>) {
        if self.analysis_job.is_some() {
            return;
        }
        let Some(project) = self.last_project.clone().map(std::path::PathBuf::from) else {
            self.push_log(
                "先打开一个工程".to_owned(),
                "Open a project first".to_owned(),
            );
            cx.notify();
            return;
        };
        // The running timer replaces any notice from the previous pass.
        self.analysis_notice = None;
        let (zh, en) = match trigger {
            AnalysisTrigger::Import => ("自动分析…", "Auto-analysing…"),
            AnalysisTrigger::Reanalysis => ("重新分析…", "Re-analysing…"),
        };
        self.push_log(zh.to_owned(), en.to_owned());
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let outcome = (|| -> recraft_common::Result<(usize, usize)> {
                let mut session = Session::open(&project)?;
                let options = recraft_analysis::AnalysisOptions {
                    cancel: Some(worker_cancel),
                    seed_range: None,
                };
                let result = recraft_analysis::analyze_with_options(&mut session, &options)?;
                recraft_analysis::persist(&mut session, &result)?;
                let min_len = recraft_analysis::string_min_len(&session);
                let strings = recraft_analysis::extract_strings(&mut session, min_len, 200_000)?;
                recraft_analysis::persist_strings(&mut session, &strings)?;
                // Names learned elsewhere reach a project without an extra command, the
                // same post-pass egui runs after analysing.
                recraft_decompile::signature::apply_builtin(&mut session, false)?;
                Ok((result.functions.len(), strings.len()))
            })();
            let message = match outcome {
                Ok((functions, strings)) => AnalysisOutcome::Done {
                    functions,
                    strings,
                    elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
                },
                Err(recraft_common::Error::Cancelled) => AnalysisOutcome::Cancelled,
                Err(error) => AnalysisOutcome::Failed(error.to_string()),
            };
            let _ = tx.send(message);
        });
        self.analysis_job = Some(AnalysisJob {
            rx,
            started: std::time::Instant::now(),
            cancel,
        });
        cx.notify();
    }

    /// Ask the worker to stop at its next cancellation checkpoint.
    pub fn cancel_analysis(&mut self, cx: &mut Context<Self>) {
        let Some(job) = self.analysis_job.as_ref() else {
            return;
        };
        job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        self.push_log(
            "正在取消分析…".to_owned(),
            "Cancelling analysis…".to_owned(),
        );
        cx.notify();
    }

    /// Is a re-analysis running? (Menu label, status bar.)
    pub fn analysis_running(&self) -> bool {
        self.analysis_job.is_some()
    }

    /// How long the running analysis has been going (status bar).
    pub fn analysis_elapsed(&self) -> Option<std::time::Duration> {
        self.analysis_job.as_ref().map(|job| job.started.elapsed())
    }

    /// Outcome of the last finished pass for the status bar (if any).
    pub fn analysis_notice(&self) -> Option<&AnalysisNotice> {
        self.analysis_notice.as_ref()
    }

    /// Drain the analysis worker (called every frame by the shell).
    ///
    /// Returns `true` when this call consumed the worker's result. The caller
    /// must then paint one more frame: Shell's status bar sees the new workspace
    /// state in this frame, while the pane entities repaint on the next one.
    /// Drain a finished background Kuna decompile. Returns `true` when a result
    /// was applied (the caller should force one more repaint).
    pub fn poll_kuna(&mut self, cx: &mut Context<Self>) -> bool {
        #[cfg(feature = "kuna")]
        {
            let Some(job) = self.kuna_job.as_ref() else {
                return false;
            };
            let message = match job.rx.try_recv() {
                Ok(message) => message,
                Err(std::sync::mpsc::TryRecvError::Empty) => return false,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Err("Kuna worker exited unexpectedly".to_owned())
                }
            };
            let Some(job) = self.kuna_job.take() else {
                return false;
            };
            if !self.kuna_backend || self.anchor.0 != job.target {
                return false;
            }
            let body = match message {
                Ok(body) => body,
                Err(error) => kuna_error_body(
                    job.target,
                    self.lang,
                    format!("// Kuna 反编译失败：{error}"),
                    format!("// Kuna decompilation failed: {error}"),
                ),
            };
            let comments = self
                .session
                .as_ref()
                .map(|session| pseudo_comments_for(session, Address::new(job.target), &body.rows))
                .unwrap_or_default();
            self.kuna_cache.insert(job.target, body.clone());
            self.pseudo = Arc::new(body.rows.clone());
            self.pseudo_title = body.title.clone();
            if let Some((zh, en)) = rejected_user_directives(&body.rejected) {
                self.push_log(zh, en);
            }
            sync_pseudo(
                &self.pseudo_view,
                self.pseudo.clone(),
                comments.clone(),
                body.literals.clone(),
                body.title.clone(),
                PseudoExtras {
                    kuna_symbols: Some(&body.symbols),
                    comment_lookup: Some(comments),
                },
                cx,
            );
            true
        }
        #[cfg(not(feature = "kuna"))]
        {
            let _ = cx;
            false
        }
    }

    pub fn kuna_running(&self) -> bool {
        self.kuna_job.is_some()
    }

    #[cfg(test)]
    pub(crate) fn anchor_for_test(&self) -> Address {
        self.anchor
    }

    /// Apply an instant token-level rename to the cached Kuna body and persist
    /// it. Returns false when the token map cannot prove the whole replacement;
    /// the caller then falls back to an edit + background Kuna rebuild.
    #[cfg(feature = "kuna")]
    #[allow(clippy::too_many_arguments)]
    fn try_kuna_token_rename(
        &mut self,
        cx: &mut Context<Self>,
        mut body: PseudoBody,
        target: KunaRenameTarget,
        func: Address,
        func_end: Address,
        from: &str,
        to: &str,
        command: &recraft_core::Command,
        log: (String, String),
    ) -> bool {
        if to.is_empty() || rows_mention_identifier(&body.rows, to) {
            return false;
        }
        let Some((rows, tokens)) = rename_kuna_tokens(&body.rows, &body.tokens, target, from, to)
        else {
            return false;
        };
        if target == KunaRenameTarget::Global && rows_mention_identifier(&rows, from) {
            // Some occurrence had no usable token: do not leave a mixed old/new
            // label on screen; fall back to a full Kuna rebuild instead.
            return false;
        }
        {
            let Some(session) = self.session.as_mut() else {
                return false;
            };
            if let Err(error) = session.execute(command.clone()) {
                let status = pick_owned(
                    self.lang,
                    format!("命令失败：{error}"),
                    format!("Command failed: {error}"),
                );
                self.disasm.update(cx, |disasm, cx| {
                    disasm.replace(Vec::new(), status);
                    cx.notify();
                });
                return true;
            }
            if target == KunaRenameTarget::Global {
                self.functions = Arc::new(function_rows(session));
                self.names = Arc::new(
                    session
                        .names()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|(addr, name)| (addr.0, name))
                        .collect(),
                );
                self.structs = Arc::new(session.structs().unwrap_or_default());
            }
        }
        body.rows = rows;
        body.tokens = tokens;
        match target {
            KunaRenameTarget::Local(symbol) => {
                body.symbols[symbol].display_name = to.to_owned();
                self.kuna_cache
                    .retain(|address, _| !(*address >= func.0 && *address < func_end.0));
            }
            KunaRenameTarget::Global => {
                // A global label can be referenced from any cached function.
                self.kuna_cache.clear();
                self.analysis_cache.clear();
            }
        }
        self.kuna_cache.insert(self.anchor.0, body.clone());
        self.pseudo = Arc::new(body.rows.clone());
        self.pseudo_title = body.title.clone();
        let comments = self
            .session
            .as_ref()
            .map(|session| pseudo_comments_for(session, self.anchor, &body.rows))
            .unwrap_or_default();
        self.push_log(log.0, log.1);
        sync_pseudo(
            &self.pseudo_view,
            self.pseudo.clone(),
            comments.clone(),
            body.literals.clone(),
            body.title.clone(),
            PseudoExtras {
                kuna_symbols: Some(&body.symbols),
                comment_lookup: Some(comments),
            },
            cx,
        );
        if target == KunaRenameTarget::Global {
            self.refresh_listing_without_kuna(cx);
        }
        true
    }

    /// Apply a rename raised from the Kuna pseudo-C pane. Kuna's printed names
    /// differ from the built-in decompiler's identifiers, so the target comes
    /// from the binding table captured with the current Kuna result.
    #[cfg(feature = "kuna")]
    fn rename_kuna_variable(
        &mut self,
        addr: Address,
        from: &str,
        to: &str,
        cx: &mut Context<Self>,
    ) {
        if to == from {
            return;
        }
        let Some((func, func_end)) = self.session.as_ref().and_then(|session| {
            session.functions().ok().and_then(|functions| {
                functions
                    .into_iter()
                    .find(|function| addr.0 >= function.start.0 && addr.0 < function.end.0)
                    .map(|function| (function.start, function.end))
            })
        }) else {
            return;
        };
        if self.kuna_job.is_some() {
            self.push_log(
                "Kuna 反编译尚未完成，请稍后再改名",
                "Kuna decompilation is still running; rename once it lands",
            );
            return;
        }
        let Some(body) = self.kuna_cache.get(&self.anchor.0).cloned() else {
            self.push_log(
                "Kuna 结果尚未就绪，请稍后再改名",
                "The Kuna result is not ready yet; rename once it lands",
            );
            return;
        };
        let mut matching = body
            .symbols
            .iter()
            .enumerate()
            .filter(|(_, symbol)| symbol.display_name == from);
        let Some((symbol_index, symbol)) = matching.next() else {
            // Not a local: try a ReCraft name (functions, imports, user-named data)
            // or a Kuna default address label such as `dat_1400183a0`.
            let address = if !from.is_empty() && rows_mention_identifier(&body.rows, from) {
                self.session.as_ref().and_then(|session| {
                    let names = session.names().unwrap_or_default();
                    let mut named = names
                        .iter()
                        .filter(|(_, name)| name == from)
                        .map(|(address, _)| *address);
                    match (named.next(), named.next()) {
                        (Some(address), None) if session.segment_containing(address).is_some() => {
                            Some(address)
                        }
                        (None, _) => kuna_default_symbol_address(from)
                            .filter(|address| session.segment_containing(*address).is_some()),
                        _ => None,
                    }
                })
            } else {
                None
            };
            if let Some(address) = address {
                let command = recraft_core::Command::Rename {
                    addr: address,
                    name: (!to.is_empty()).then(|| to.to_owned()),
                };
                if self.try_kuna_token_rename(
                    cx,
                    body,
                    KunaRenameTarget::Global,
                    func,
                    func_end,
                    from,
                    to,
                    &command,
                    (
                        format!("符号 {from} 改名为 {to}"),
                        format!("Renamed symbol {from} to {to}"),
                    ),
                ) {
                    return;
                }
                self.push_log(
                    format!("符号 {from} 改名为 {to}"),
                    format!("Renamed symbol {from} to {to}"),
                );
                self.edit(cx, command);
                return;
            }
            self.push_log(
                format!("符号 {from} 没有可写回 ReCraft 的绑定或地址"),
                format!("Symbol {from} has no ReCraft binding or address"),
            );
            return;
        };
        if matching.next().is_some() {
            self.push_log(
                format!("变量 {from} 的绑定不唯一，未执行改名"),
                format!("Variable {from} has an ambiguous binding; rename skipped"),
            );
            return;
        }
        let binding = symbol.binding.clone();
        let native_key = symbol.native_key.clone();
        let name = (!to.is_empty()).then(|| to.to_owned());
        let command = match (binding, native_key) {
            (Some(PseudoBinding::Stack { offset }), _) => {
                recraft_core::Command::RenameVar { func, offset, name }
            }
            (Some(PseudoBinding::Local { original }), _) => recraft_core::Command::RenameLocalVar {
                func,
                original,
                name,
            },
            (None, Some(original)) => {
                // Kuna-native fallback: keep the alias in ReCraft's local alias
                // table under a `kuna:` key; the adapter resolves it on every run.
                recraft_core::Command::RenameLocalVar {
                    func,
                    original,
                    name,
                }
            }
            (None, None) => {
                self.push_log(
                    format!("变量 {from} 暂无可写回 ReCraft 的绑定"),
                    format!("Variable {from} has no ReCraft binding yet"),
                );
                return;
            }
        };
        // Instant path: the Kuna C is rewritten from its own variable token map
        // and the alias is persisted; no background Kuna run is needed now. A
        // later Kuna decompile injects the same alias through assertions, and a
        // rename that cannot be proven from the token map falls back to that job.
        if self.try_kuna_token_rename(
            cx,
            body,
            KunaRenameTarget::Local(symbol_index),
            func,
            func_end,
            from,
            to,
            &command,
            (
                format!("变量 {from} 改名为 {to}"),
                format!("Renamed variable {from} to {to}"),
            ),
        ) {
            return;
        }
        self.push_log(
            format!("变量 {from} 改名为 {to}"),
            format!("Renamed variable {from} to {to}"),
        );
        self.edit(cx, command);
    }

    /// Apply a Pseudo comment from the Kuna view without re-running Kuna: the
    /// comment is an overlay rendered by `PseudoView`, exactly like the
    /// built-in view. Only the changed comment rows are re-overlaid.
    #[cfg(feature = "kuna")]
    fn edit_kuna_comment(&mut self, cx: &mut Context<Self>, addr: Address, text: String) {
        {
            let Some(session) = self.session.as_mut() else {
                return;
            };
            if let Err(error) = session.execute(recraft_core::Command::SetComment {
                addr,
                kind: recraft_core::CommentKind::Pseudo,
                text: if text.is_empty() { None } else { Some(text) },
            }) {
                let status = pick_owned(
                    self.lang,
                    format!("命令失败：{error}"),
                    format!("Command failed: {error}"),
                );
                self.disasm.update(cx, |disasm, cx| {
                    disasm.replace(Vec::new(), status);
                    cx.notify();
                });
                return;
            }
        }
        self.push_log(
            format!("行尾注释 {:016X}", addr.0),
            format!("Trailing comment {:016X}", addr.0),
        );
        // If a background job is still regenerating the current body, its
        // landing pass reads the new comment set from the session.
        if self.kuna_running() {
            return;
        }
        let Some(body) = self.kuna_cache.get(&self.anchor.0).cloned() else {
            return;
        };
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let comments = pseudo_comments_for(session, self.anchor, &body.rows);
        let rows = Arc::new(body.rows.clone());
        self.pseudo = rows.clone();
        self.pseudo_title = body.title.clone();
        sync_pseudo(
            &self.pseudo_view,
            rows,
            comments.clone(),
            body.literals.clone(),
            body.title.clone(),
            PseudoExtras {
                kuna_symbols: Some(&body.symbols),
                comment_lookup: Some(comments),
            },
            cx,
        );
    }

    pub fn poll_analysis(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(job) = self.analysis_job.as_ref() else {
            return false;
        };
        let message = match job.rx.try_recv() {
            Ok(message) => message,
            Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                AnalysisOutcome::Failed("分析线程意外退出".to_owned())
            }
        };
        self.analysis_job = None;
        self.analysis_notice = Some(match &message {
            AnalysisOutcome::Done {
                functions,
                strings,
                elapsed_ms,
            } => AnalysisNotice::Done {
                functions: *functions,
                strings: *strings,
                elapsed_ms: *elapsed_ms,
            },
            AnalysisOutcome::Cancelled => AnalysisNotice::Cancelled,
            AnalysisOutcome::Failed(error) => AnalysisNotice::Failed(error.clone()),
        });
        match message {
            AnalysisOutcome::Done {
                functions,
                strings,
                elapsed_ms,
            } => {
                self.analysis_cache.clear();
                self.kuna_cache.clear();
                if let Some(session) = self.session.take() {
                    // The worker committed function starts and names on its own connection:
                    // the listing's symbol table and every list snapshot must be rebuilt.
                    session.invalidate_listing_symbols();
                    let rows = read_strings(&session);
                    let functions = Arc::new(function_rows(&session));
                    let names = Arc::new(
                        session
                            .names()
                            .unwrap_or_default()
                            .into_iter()
                            .map(|(addr, name)| (addr.0, name))
                            .collect(),
                    );
                    let structs = Arc::new(session.structs().unwrap_or_default());
                    self.session = Some(session);
                    self.set_string_rows(rows);
                    self.functions = functions;
                    self.names = names;
                    self.structs = structs;
                }
                if let Some(session) = self.session.as_mut() {
                    self.nav = nav_model(session, &self.functions, &self.imports);
                    self.graph = graph_for(session, self.anchor, self.lang);
                }
                self.reload(cx);
                // A freshly analysed program opens at its program entry: `main` when
                // analysis identified it, otherwise the loader entry `start` (or the
                // DLL equivalent). Do not leave the view on whichever function sorts
                // first in the list.
                if let Some(target) = self.session.as_ref().map(analysis_landing) {
                    self.jump_to(target, cx);
                }
                if let Some(request) = self.xrefs_query.clone() {
                    self.show_xrefs(request, cx);
                }
                self.push_log(
                    format!(
                        "分析完成：{functions} 个函数 / {strings} 条字符串（{elapsed_ms:.0} ms）"
                    ),
                    format!(
                        "Analysis done: {functions} functions / {strings} strings ({elapsed_ms:.0} ms)"
                    ),
                );
            }
            AnalysisOutcome::Cancelled => {
                self.push_log("分析已取消".to_owned(), "Analysis cancelled".to_owned());
            }
            AnalysisOutcome::Failed(error) => {
                self.push_log(
                    format!("分析失败：{error}"),
                    format!("Analysis failed: {error}"),
                );
            }
        }
        cx.notify();
        true
    }

    /// Open the Strings pane's edit bar, pre-filled with the row's decoded text.
    pub fn open_string_edit(&mut self, addr: u64, text: String, cx: &mut Context<Self>) {
        self.string_edit = Some(StringEditDraft { addr, text });
        cx.notify();
    }

    /// Close the edit bar without writing.
    pub fn cancel_string_edit(&mut self, cx: &mut Context<Self>) {
        if self.string_edit.take().is_some() {
            cx.notify();
        }
    }

    /// Write the edit bar back through `SetString` (empty text clears the override).
    pub fn commit_string_edit(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.string_edit.take() else {
            return;
        };
        let text = (!draft.text.is_empty()).then_some(draft.text);
        let result = match self.session.as_mut() {
            Some(session) => session.execute(recraft_core::Command::SetString {
                addr: recraft_common::Address(draft.addr),
                text,
                hidden: false,
            }),
            None => return,
        };
        match result {
            Ok(_) => {
                self.push_log(
                    format!("字符串已更新：{:016X}", draft.addr),
                    format!("String updated: {:016X}", draft.addr),
                );
                self.refresh_after_string_change(cx);
            }
            Err(error) => {
                self.push_log(
                    format!("字符串更新失败：{error}"),
                    format!("String update failed: {error}"),
                );
                cx.notify();
            }
        }
    }

    /// Hide a string (IDA's `Delete`) or restore the original text (`恢复`).
    pub fn set_string_hidden(&mut self, addr: u64, hidden: bool, cx: &mut Context<Self>) {
        let result = match self.session.as_mut() {
            Some(session) => {
                let text = if hidden {
                    None
                } else {
                    session
                        .string_override_at(recraft_common::Address(addr))
                        .ok()
                        .flatten()
                        .and_then(|edit| edit.text)
                };
                session.execute(recraft_core::Command::SetString {
                    addr: recraft_common::Address(addr),
                    text,
                    hidden,
                })
            }
            None => return,
        };
        match result {
            Ok(_) => {
                self.push_log(
                    if hidden {
                        format!("已隐藏字符串：{:016X}", addr)
                    } else {
                        format!("已恢复字符串：{:016X}", addr)
                    },
                    if hidden {
                        format!("String hidden: {:016X}", addr)
                    } else {
                        format!("String restored: {:016X}", addr)
                    },
                );
                self.refresh_after_string_change(cx);
            }
            Err(error) => {
                self.push_log(
                    format!("字符串写回失败：{error}"),
                    format!("String write failed: {error}"),
                );
                cx.notify();
            }
        }
    }

    /// Re-read the string rows and everything that shows literals (listing, pseudo-C).
    fn refresh_after_string_change(&mut self, cx: &mut Context<Self>) {
        let rows = match self.session.as_ref() {
            Some(session) => read_strings(session),
            None => Vec::new(),
        };
        self.set_string_rows(rows);
        self.analysis_cache.clear();
        self.kuna_cache.clear();
        self.refresh_after_edit(cx);
        cx.notify();
    }

    /// IDA's `U`: let the core turn the selected listing items into undefined bytes and
    /// hide any strings they contain in one undo batch, then refresh every view that
    /// reads strings or the listing.
    fn undefine_items(&mut self, first: Address, last: Address, cx: &mut Context<Self>) {
        let Some(mut session) = self.session.take() else {
            self.push_log(
                "先打开一个工程".to_owned(),
                "Open a project first".to_owned(),
            );
            cx.notify();
            return;
        };
        let result = {
            let hints = ListingHints {
                strings: &self.strings_hint,
                literals: &[],
            };
            session.undefine_listing_items(first, last, hints)
        };
        self.session = Some(session);
        match result {
            Ok(true) => {
                self.push_log(
                    format!("取消定义 {:016X}..{:016X}", first.0, last.0),
                    format!("Undefined {:016X}..{:016X}", first.0, last.0),
                );
                self.refresh_after_string_change(cx);
            }
            Ok(false) => cx.notify(),
            Err(error) => {
                self.push_log(
                    format!("取消定义失败：{error}"),
                    format!("Undefine failed: {error}"),
                );
                cx.notify();
            }
        }
    }

    /// IDA's `A` / "标为字符串": create an ASCII string item at `first`, or from the
    /// explicit multi-row selection through `last_selected`. One refusal path leaves
    /// the project untouched; a creation or restore is one undo batch in core.
    pub fn mark_as_string(
        &mut self,
        first: Address,
        last_selected: Option<Address>,
        cx: &mut Context<Self>,
    ) {
        let Some(mut session) = self.session.take() else {
            self.push_log(
                "先打开一个工程".to_owned(),
                "Open a project first".to_owned(),
            );
            cx.notify();
            return;
        };
        let hints = ListingHints {
            strings: &self.strings_hint,
            literals: &[],
        };
        let result = session.make_string_item(first, last_selected, hints);
        self.session = Some(session);
        match result {
            Ok(recraft_core::MakeStringOutcome::Created { addr, len }) => {
                self.push_log(
                    format!("已标为字符串：{:016X}（{len} 字节）", addr.0),
                    format!("Marked as string: {:016X} ({len} bytes)", addr.0),
                );
                self.refresh_after_string_change(cx);
            }
            Ok(recraft_core::MakeStringOutcome::Restored { addr }) => {
                self.push_log(
                    format!("已恢复字符串：{:016X}", addr.0),
                    format!("String restored: {:016X}", addr.0),
                );
                self.refresh_after_string_change(cx);
            }
            Ok(recraft_core::MakeStringOutcome::AlreadyPresent { addr }) => {
                self.push_log(
                    format!("已是字符串：{:016X}，未改动", addr.0),
                    format!("Already a string: {:016X}; nothing changed", addr.0),
                );
                cx.notify();
            }
            Ok(recraft_core::MakeStringOutcome::NotUndefined { addr }) => {
                self.push_log(
                    format!("{:016X} 不是未定义字节，未创建；请先按 U 取消定义", addr.0),
                    format!(
                        "{:016X} is not undefined; nothing created. Press U first",
                        addr.0
                    ),
                );
                cx.notify();
            }
            Ok(recraft_core::MakeStringOutcome::OverlapsString { addr }) => {
                self.push_log(
                    format!("目标与已有字符串 {:016X} 重叠，未创建", addr.0),
                    format!(
                        "Target overlaps existing string {:016X}; nothing created",
                        addr.0
                    ),
                );
                cx.notify();
            }
            Ok(recraft_core::MakeStringOutcome::NoTerminatedText { addr }) => {
                self.push_log(
                    format!("{:016X} 起没有合法、以 NUL 收尾的 ASCII 字符串", addr.0),
                    format!(
                        "No valid NUL-terminated ASCII string starts at {:016X}",
                        addr.0
                    ),
                );
                cx.notify();
            }
            Err(error) => {
                self.push_log(
                    format!("标为字符串失败：{error}"),
                    format!("Mark as string failed: {error}"),
                );
                cx.notify();
            }
        }
    }

    /// Undo the last session edit (`Ctrl+Z`), then refresh everything.
    pub fn undo(&mut self, cx: &mut Context<Self>) {
        let changed = match self.session.as_mut() {
            Some(session) => match session.undo() {
                Ok(effect) => effect.is_some(),
                Err(error) => {
                    self.push_log(
                        format!("撤销失败：{error}"),
                        format!("Undo failed: {error}"),
                    );
                    false
                }
            },
            None => false,
        };
        if changed {
            self.push_log("撤销".to_owned(), "Undo".to_owned());
            self.refresh_after_edit(cx);
        }
    }

    /// Redo the last undone edit (`Ctrl+Y`), then refresh everything.
    pub fn redo(&mut self, cx: &mut Context<Self>) {
        let changed = match self.session.as_mut() {
            Some(session) => match session.redo() {
                Ok(effect) => effect.is_some(),
                Err(error) => {
                    self.push_log(
                        format!("重做失败：{error}"),
                        format!("Redo failed: {error}"),
                    );
                    false
                }
            },
            None => false,
        };
        if changed {
            self.push_log("重做".to_owned(), "Redo".to_owned());
            self.refresh_after_edit(cx);
        }
    }

    /// Re-read the name tables, then the anchor window (after an edit).
    fn refresh_after_edit(&mut self, cx: &mut Context<Self>) {
        self.kuna_cache.clear();
        // String overrides are user data too: an undo of `SetString` must repaint the
        // Strings pane, not just the listing.
        let rows = match self.session.as_ref() {
            Some(session) => read_strings(session),
            None => Vec::new(),
        };
        self.set_string_rows(rows);
        if let Some(session) = self.session.as_mut() {
            self.functions = Arc::new(function_rows(session));
            self.names = Arc::new(
                session
                    .names()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(addr, name)| (addr.0, name))
                    .collect(),
            );
            self.structs = Arc::new(session.structs().unwrap_or_default());
        }
        self.reload(cx);
    }

    /// Follow a language switch for the statuses that are still plain strings — the
    /// listing's (a project path or message) and a failed operand follow. The AI and
    /// MCP status lines are values ([`AiStatus`], [`McpStatus`]); the no-project label
    /// is computed when the status bar renders.
    fn retranslate_status(&mut self) {
        let lang = self.lang;
        if self.status == "无可跟随目标" || self.status == "No followable target" {
            // Double-clicking a line that names nothing (see [`Self::follow_operand`]).
            self.status = pick_owned(lang, "无可跟随目标", "No followable target");
        }
    }

    /// Drop the per-language analysis cache (graph node titles, pseudo title) after a
    /// language switch and rebuild the panes that show them.
    pub fn clear_analysis_cache(&mut self, cx: &mut Context<Self>) {
        self.retranslate_status();
        self.analysis_cache.clear();
        self.kuna_cache.clear();
        self.reload(cx);
        // The graph is a snapshot too: its node titles and its header carry text.
        if let Some(session) = self.session.as_mut() {
            let anchor = self.anchor;
            self.graph = graph_for(session, anchor, self.lang);
        }
        // The xref window's title is rendered text; re-running the query re-renders it.
        if let Some(request) = self.xrefs_query.clone() {
            self.show_xrefs(request, cx);
        }
        cx.notify();
    }

    /// Re-read the listing window at the current anchor (after an edit).
    fn reload(&mut self, cx: &mut Context<Self>) {
        let anchor = self.anchor;
        self.kuna_job = None;
        let kuna_backend = self.kuna_backend;
        // After an edit (rename/undo/redo), keep the previous body on screen while
        // the worker regenerates it. Replacing it with a placeholder made every
        // rename look like a blank/frozen pane; the landing result still replaces
        // it through poll_kuna.
        let keep_kuna_body = {
            #[cfg(feature = "kuna")]
            {
                kuna_backend && !self.pseudo.is_empty()
            }
            #[cfg(not(feature = "kuna"))]
            {
                let _ = kuna_backend;
                false
            }
        };
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let (items, next) = load_page(&self.strings_hint, session, anchor);
        self.next_start = next;
        let (body, pseudo_comments, comment_lookup) = {
            #[cfg(feature = "kuna")]
            {
                if kuna_backend {
                    self.kuna_job = Some(start_kuna_job(session, anchor, self.lang));
                    let placeholder = kuna_placeholder_body(anchor.0, self.lang);
                    (placeholder, std::collections::BTreeMap::new(), None)
                } else {
                    let body = pseudo_for_backend(
                        session,
                        anchor,
                        self.lang,
                        kuna_backend,
                        &mut self.kuna_cache,
                    );
                    let comments = pseudo_comments_for(session, anchor, &body.rows);
                    (body, comments, None)
                }
            }
            #[cfg(not(feature = "kuna"))]
            {
                let body = pseudo_for_backend(
                    session,
                    anchor,
                    self.lang,
                    kuna_backend,
                    &mut self.kuna_cache,
                );
                let comments = pseudo_comments_for(session, anchor, &body.rows);
                (body, comments, None)
            }
        };
        if !keep_kuna_body {
            self.pseudo = Arc::new(body.rows.clone());
            self.pseudo_title = body.title.clone();
            let kuna_symbols = kuna_backend.then(|| body.symbols.clone());
            sync_pseudo(
                &self.pseudo_view,
                self.pseudo.clone(),
                pseudo_comments,
                body.literals.clone(),
                self.pseudo_title.clone(),
                PseudoExtras {
                    kuna_symbols: kuna_symbols.as_deref(),
                    comment_lookup,
                },
                cx,
            );
        }
        self.hex = Arc::new(hex_rows(session, anchor));
        let status = self.status.clone();
        self.disasm.update(cx, |disasm, cx| {
            disasm.replace(items, status);
            cx.notify();
        });
        // Edits, renames and analysis can rebuild `functions` without changing the
        // anchor; the row that owns it may have moved in the refreshed list.
        self.sync_function_cursor();
        self.remember_current_function();
    }

    /// A global label can appear in the disassembly pane as well as the pseudo-C.
    /// Refresh the listing and hex dump after an instant token rename without
    /// scheduling the Kuna worker that `reload` would start.
    #[cfg(feature = "kuna")]
    fn refresh_listing_without_kuna(&mut self, cx: &mut Context<Self>) {
        let anchor = self.anchor;
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let (items, next) = load_page(&self.strings_hint, session, anchor);
        self.next_start = next;
        self.hex = Arc::new(hex_rows(session, anchor));
        let status = self.status.clone();
        self.disasm.update(cx, |disasm, cx| {
            disasm.replace(items, status);
            cx.notify();
        });
        self.sync_function_cursor();
        self.remember_current_function();
    }

    /// Options → 切换 Kuna 反编译（实验）. Only present in the `--features kuna` build.
    #[cfg(feature = "kuna")]
    pub fn toggle_kuna_backend(&mut self, cx: &mut Context<Self>) {
        self.kuna_backend = !self.kuna_backend;
        self.analysis_cache.clear();
        self.kuna_cache.clear();
        self.kuna_job = None;
        let (zh, en) = if self.kuna_backend {
            (
                "反编译后端：Kuna（实验，只读）",
                "Decompiler backend: Kuna (experimental, read-only)",
            )
        } else {
            ("反编译后端：内置", "Decompiler backend: built-in")
        };
        self.push_log(zh, en);
        self.status = pick_owned(self.lang, zh, en);
        self.reload(cx);
        cx.notify();
    }

    /// Refresh the side-pane snapshots (names and functions change with renames).
    #[allow(dead_code)] // used by the S7 persistence path
    fn refresh_lists(&mut self, session: &mut Session) {
        let segments = session.segments().to_vec();
        self.functions = Arc::new(
            session
                .functions_named()
                .unwrap_or_default()
                .into_iter()
                .map(|(function, name)| {
                    let label = name.unwrap_or_else(|| format!("sub_{:X}", function.start.0));
                    // IDA columns: name, segment, offset inside it, length.
                    let (segment, offset) = segment_of(&segments, function.start.0);
                    let len = function.end.0.saturating_sub(function.start.0);
                    (
                        function.start.0,
                        // Compact so the four columns fit a 380px pane: name, seg+off, len.
                        format!("{label} {segment}+{offset:x} {len:x}"),
                    )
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
        self.sync_function_cursor();
        self.remember_current_function();
    }

    /// Resolve what `X` found in the decompiled view and open IDA's xrefs window.
    fn open_pseudo_xrefs(
        &mut self,
        target: crate::pseudo::XrefTarget,
        anchor: Address,
        cx: &mut Context<Self>,
    ) {
        use crate::pseudo::XrefTarget;
        let outcome: Result<XrefRequest, String> = {
            let Some(session) = self.session.as_ref() else {
                return;
            };
            let request =
                |addr: Address, name: Option<String>, local: Option<String>| XrefRequest {
                    addr,
                    incoming: true,
                    origin: XrefOrigin::Decompile,
                    anchor: self.statement_anchor(anchor),
                    name,
                    local,
                };
            match target {
                // The caret names nothing: ask about the row's own address.
                XrefTarget::Statement => Ok(request(anchor, None, None)),
                // A keyboard-only row cursor: keep the old heuristic of asking
                // about the first symbol on the row the session knows, else the
                // row address.
                XrefTarget::Row => Ok(match pseudo_symbol_at(&self.pseudo, session, anchor) {
                    Some((addr, name)) => request(addr, Some(name), None),
                    None => request(anchor, None, None),
                }),
                XrefTarget::Literal(addr) => Ok(request(addr, None, None)),
                XrefTarget::Symbol { name, addr } => {
                    if session.segment_containing(addr).is_some() {
                        Ok(request(addr, Some(name), None))
                    } else {
                        Err(name)
                    }
                }
                XrefTarget::Name(name) => match session.addr_of_name(&name).ok().flatten() {
                    Some(addr) => Ok(request(addr, Some(name), None)),
                    None => Err(name),
                },
                XrefTarget::Local(name) => Ok(request(anchor, Some(name.clone()), Some(name))),
                XrefTarget::Unknown(name) => Err(name),
            }
        };
        let request = match outcome {
            Ok(request) => request,
            Err(name) => {
                self.report_no_xrefs(&name, cx);
                return;
            }
        };
        let label = request
            .name
            .clone()
            .unwrap_or_else(|| format!("{:016X}", request.addr.0));
        self.push_log(
            format!("交叉引用 {label}"),
            format!("Cross references {label}"),
        );
        self.show_xrefs(request, cx);
        // The xref window is an overlay of the decompile view itself, so `X`
        // stays right here instead of switching to the listing.
        self.focus_request = Some(crate::panes::Pane::Pseudo);
        cx.notify();
    }

    /// `X` over an identifier nothing knows: say so on the status line instead
    /// of opening an empty cross-reference window.
    fn report_no_xrefs(&mut self, name: &str, cx: &mut Context<Self>) {
        self.status = pick_owned(
            self.lang,
            format!("{name} 没有交叉引用"),
            format!("No cross references for {name}"),
        );
        cx.notify();
    }

    /// Follow a row of the xref window that was opened from the decompiled
    /// view: stay in the pseudocode when the target has a pseudo-C row, move to
    /// the function that owns it (with history), and fall back to the listing
    /// only for data, which has no pseudo-C row of its own.
    fn follow_decompiled(&mut self, addr: Address, cx: &mut Context<Self>) {
        let function = self
            .session
            .as_ref()
            .and_then(|session| session.functions().ok())
            .and_then(|functions| {
                functions
                    .into_iter()
                    .find(|function| addr.0 >= function.start.0 && addr.0 < function.end.0)
            });
        let Some(function) = function else {
            // Data target: no pseudo-C row exists, so the listing is the right view.
            self.jump_to(addr, cx);
            self.focus_request = Some(crate::panes::Pane::View);
            cx.notify();
            return;
        };
        let same_function = self.pseudo_view.read(cx).function_start() == Some(function.start);
        if !same_function {
            self.jump_to(addr, cx);
        }
        let selected = self
            .pseudo_view
            .update(cx, |view, cx| view.select_address(addr, cx));
        self.focus_request = Some(if selected {
            crate::panes::Pane::Pseudo
        } else {
            // The function is in the pseudocode but the address has no row at or
            // before it: the listing still shows the exact reference.
            if same_function {
                self.jump_to(addr, cx);
            }
            crate::panes::Pane::View
        });
        cx.notify();
    }

    /// Follow a local-variable use row to the exact pseudocode line that
    /// produced it: declaration rows and the signature often share the
    /// function's start address, so an address lookup alone would land on the
    /// wrong row.
    fn follow_decompiled_row(&mut self, addr: Address, row: usize, cx: &mut Context<Self>) {
        let function = self
            .session
            .as_ref()
            .and_then(|session| session.functions().ok())
            .and_then(|functions| {
                functions
                    .into_iter()
                    .find(|function| addr.0 >= function.start.0 && addr.0 < function.end.0)
            });
        let Some(function) = function else {
            self.follow_decompiled(addr, cx);
            return;
        };
        let same_function = self.pseudo_view.read(cx).function_start() == Some(function.start);
        if !same_function {
            self.jump_to(addr, cx);
        }
        if self
            .pseudo_view
            .update(cx, |view, cx| view.select_row(row, addr, cx))
        {
            self.focus_request = Some(crate::panes::Pane::Pseudo);
            cx.notify();
            return;
        }
        self.follow_decompiled(addr, cx);
    }

    /// The decompile statement at `start`: the next larger row address (structured
    /// rows are not in address order, so the *next row* is not the next statement),
    /// else the end of the containing function.
    fn statement_anchor(&self, start: Address) -> Option<XrefAnchor> {
        let next = self
            .pseudo
            .iter()
            .map(|(addr, _)| *addr)
            .filter(|addr| *addr > start.0)
            .min();
        let end = next.map(Address::new).or_else(|| {
            let session = self.session.as_ref()?;
            let functions = session.functions().ok()?;
            let index = functions
                .partition_point(|function| function.start <= start)
                .checked_sub(1)?;
            (start < functions[index].end).then_some(functions[index].end)
        });
        Some(XrefAnchor::Statement { start, end })
    }

    /// `X` / `Ctrl+J`: list the xrefs in IDA's window shape.
    ///
    /// The listing's `X` asks about the *item under the cursor* (IDA's "xref to
    /// operand"): a string or global loaded by the instruction, or the callee of a
    /// call, not the instruction's own address. The decompile view has already
    /// resolved what its caret names (`open_pseudo_xrefs`); this builds the rows.
    /// A local variable has no address, so its rows are the uses inside the
    /// decompiled function on screen, with IDA's `define`/`write`/`read`/`offset`
    /// type letters.
    pub fn show_xrefs(&mut self, request: XrefRequest, cx: &mut Context<Self>) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let mut target = request.addr;
        if request.incoming && request.local.is_none() && request.origin == XrefOrigin::Listing {
            target = operand_target(session, target);
        }
        let functions = session.functions().unwrap_or_default();
        let label = xref_title_name(session, &functions, target, request.name.as_deref());
        let title = if request.incoming {
            pick_owned(
                self.lang,
                format!("交叉引用 {label}"),
                format!("Cross references {label}"),
            )
        } else {
            pick_owned(
                self.lang,
                format!("引用出去 {label}"),
                format!("References out {label}"),
            )
        };
        let cursor_addr = request.anchor.map(XrefAnchor::address).unwrap_or(target);
        let mut rows: Vec<crate::disasm::XrefRow> = Vec::new();
        if let Some(local) = request.local.as_deref() {
            let uses = self.pseudo_view.read(cx).local_xrefs(local);
            rows.reserve(uses.len());
            for used in uses {
                let site = Address::new(used.addr);
                rows.push(crate::disasm::XrefRow {
                    addr: used.addr,
                    pseudo_row: Some(used.row),
                    up: site < cursor_addr,
                    kind: used.kind,
                    kind_name: used.kind_name,
                    label: recraft_core::site_label(session, &functions, site)
                        .unwrap_or_else(|_| format!("{:016X}", site.0)),
                    text: used.text,
                    current: request.anchor.is_some_and(|anchor| anchor.matches(site)),
                });
            }
        } else {
            let entries = if request.incoming {
                session.xrefs_to(target).unwrap_or_default()
            } else {
                session.xrefs_from(target).unwrap_or_default()
            };
            let literal = if request.incoming {
                session.string_at(target).ok().flatten()
            } else {
                None
            };
            let session = self.session.as_mut().expect("checked above");
            rows.reserve(entries.len());
            for entry in &entries {
                let site = if request.incoming {
                    entry.from
                } else {
                    entry.to
                };
                let (kind, kind_name, mut text) = match session
                    .image()
                    .pdata_entries
                    .iter()
                    .find(|pdata| pdata.entry == site)
                    .copied()
                {
                    Some(pdata) => ('o', "offset", runtime_function_text(session, pdata)),
                    None => {
                        let letter = recraft_core::xref_letter(session, *entry).unwrap_or('?');
                        let kind_name = match letter {
                            'p' => "call",
                            'j' => "jump",
                            'o' => "offset",
                            'w' => "write",
                            'r' => "read",
                            _ => "other",
                        };
                        (letter, kind_name, xref_site_text(session, site))
                    }
                };
                if let Some(literal) = &literal {
                    text.push_str("  ; ");
                    text.push_str(&quote_literal(literal, 64));
                }
                rows.push(crate::disasm::XrefRow {
                    addr: site.0,
                    pseudo_row: None,
                    up: site < cursor_addr,
                    kind,
                    kind_name,
                    label: recraft_core::site_label(session, &functions, site)
                        .unwrap_or_else(|_| format!("{:016X}", site.0)),
                    text,
                    current: request.incoming
                        && request
                            .anchor
                            .is_some_and(|anchor| anchor.matches(entry.from)),
                });
            }
        }
        let pane: Rows = Arc::new(
            rows.iter()
                .map(|row| {
                    let arrow = if row.current {
                        '▶'
                    } else if row.up {
                        '↑'
                    } else {
                        '↓'
                    };
                    (
                        row.addr,
                        format!("{arrow} {} {}  {}", row.kind, row.label, row.text),
                    )
                })
                .collect(),
        );
        self.xrefs = pane;
        self.xrefs_title = title.clone();
        let origin = request.origin;
        self.xrefs_query = Some(request);
        if origin == XrefOrigin::Decompile {
            // `X` asked in the decompile view: draw the overlay there so the
            // decompile tab stays in front (IDA does not jump to disassembly).
            self.disasm.update(cx, |disasm, cx| {
                disasm.close_xref();
                cx.notify();
            });
            self.pseudo_view.update(cx, |pseudo, cx| {
                pseudo.show_xrefs(title, rows);
                cx.notify();
            });
        } else {
            self.pseudo_view.update(cx, |pseudo, cx| {
                pseudo.close_xref();
                cx.notify();
            });
            self.disasm.update(cx, |disasm, cx| {
                disasm.show_xrefs(title, rows);
                cx.notify();
            });
        }
    }

    /// Show `addr` as the first row (side-pane click, `G`, xref follow).
    pub fn jump_to(&mut self, addr: Address, cx: &mut Context<Self>) {
        let kuna_backend = self.kuna_backend;
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let (items, next) = load_page(&self.strings_hint, session, addr);
        self.next_start = next;
        self.anchor = addr;
        self.hex = Arc::new(hex_rows(session, addr));
        if items.is_empty() {
            self.sync_function_cursor();
            self.remember_current_function();
            return;
        }
        #[cfg(feature = "kuna")]
        if kuna_backend {
            let graph = graph_for(session, addr, self.lang);
            let (body, cached) = if let Some(cached) = self.kuna_cache.get(&addr.0).cloned() {
                self.kuna_job = None;
                (cached, true)
            } else {
                self.kuna_job = Some(start_kuna_job(session, addr, self.lang));
                (kuna_placeholder_body(addr.0, self.lang), false)
            };
            let comments = if cached {
                pseudo_comments_for(session, addr, &body.rows)
            } else {
                std::collections::BTreeMap::new()
            };
            let comment_lookup = cached.then(|| comments.clone());
            let pseudo = Arc::new(body.rows.clone());
            self.pseudo = pseudo.clone();
            self.pseudo_title = body.title.clone();
            sync_pseudo(
                &self.pseudo_view,
                pseudo,
                comments,
                body.literals.clone(),
                body.title.clone(),
                PseudoExtras {
                    kuna_symbols: Some(&body.symbols),
                    comment_lookup,
                },
                cx,
            );
            self.graph = graph;
            self.sync_function_cursor();
            self.remember_current_function();
            let status = self.status.clone();
            self.disasm.update(cx, |disasm, cx| {
                disasm.replace(items, status);
                cx.notify();
            });
            record_history(&mut self.history, &mut self.history_ix, addr);
            return;
        }
        self.kuna_job = None;
        // Decompiling and building the CFG cost 7–17 ms and 0.4–1 ms; visiting the same
        // function again (going back in the list) should not pay for them twice.
        let cached = self.analysis_cache.get(&addr.0).cloned();
        let (pseudo, pseudo_literals, pseudo_title, graph) = match cached {
            Some(entry) => entry,
            None => {
                let body = pseudo_for_backend(
                    session,
                    addr,
                    self.lang,
                    kuna_backend,
                    &mut self.kuna_cache,
                );
                let graph = graph_for(session, addr, self.lang);
                let entry = (Arc::new(body.rows), body.literals, body.title, graph);
                if self.analysis_cache.len() >= 32 {
                    self.analysis_cache.clear();
                }
                self.analysis_cache.insert(addr.0, entry.clone());
                entry
            }
        };
        let pseudo_comments = pseudo_comments_for(session, addr, &pseudo);
        self.pseudo = pseudo;
        self.pseudo_title = pseudo_title;
        sync_pseudo(
            &self.pseudo_view,
            self.pseudo.clone(),
            pseudo_comments,
            pseudo_literals,
            self.pseudo_title.clone(),
            PseudoExtras::default(),
            cx,
        );
        self.graph = graph;
        self.sync_function_cursor();
        self.remember_current_function();
        let status = self.status.clone();
        self.disasm.update(cx, |disasm, cx| {
            disasm.replace(items, status);
            cx.notify();
        });
        record_history(&mut self.history, &mut self.history_ix, addr);
    }

    /// IDA's double click / `Enter` on a listing row: go where the line's operand points.
    ///
    /// `operand_target` is the same resolution `X` uses — the string or global a `lea` /
    /// `mov` loads, or the callee of a `call` / the label of a `jmp` — so a double click
    /// on `lea rcx, asc_1400183c0` opens the string's data rows (`db '…',0`) instead of
    /// sitting still. A row that names nothing (a register move, `ret`, a data row) has no
    /// target: IDA reports it and stays put, so the status line says so rather than the
    /// history collecting a do-nothing entry.
    pub fn follow_operand(&mut self, addr: Address, cx: &mut Context<Self>) {
        // No project open: there is no session, so there is nothing to resolve and
        // nothing worth saying about it.
        let Some(target) = self
            .session
            .as_ref()
            .map(|session| operand_target(session, addr))
        else {
            return;
        };
        match target {
            target if target != addr => {
                self.push_log(
                    format!("跟随操作数 {:016X} → {:016X}", addr.0, target.0),
                    format!("Followed operand {:016X} → {:016X}", addr.0, target.0),
                );
                self.jump_to(target, cx);
            }
            _ => {
                self.push_log(
                    format!("无可跟随目标 {:016X}", addr.0),
                    format!("No followable target {:016X}", addr.0),
                );
                self.status = pick_owned(
                    self.lang,
                    "无可跟随目标".to_owned(),
                    "No followable target".to_owned(),
                );
                cx.notify();
            }
        }
    }

    /// IDA's `Esc`: step back in the navigation history.
    pub fn back(&mut self, cx: &mut Context<Self>) {
        if let Some(addr) = step_history(&mut self.history, &mut self.history_ix, false) {
            self.navigate_without_history(addr, cx);
        }
    }

    /// Forward in the navigation history (no key; the palette uses it).
    pub fn forward(&mut self, cx: &mut Context<Self>) {
        if let Some(addr) = step_history(&mut self.history, &mut self.history_ix, true) {
            self.navigate_without_history(addr, cx);
        }
    }

    /// Jump without pushing a new history entry.
    fn navigate_without_history(&mut self, addr: Address, cx: &mut Context<Self>) {
        let saved = self.history_ix;
        self.jump_to(addr, cx);
        self.history_ix = saved;
    }
}

/// Append `addr` to the navigation history, dropping any forward entries.
fn record_history(history: &mut Vec<Address>, ix: &mut usize, addr: Address) {
    while history.len() > *ix + 1 {
        history.pop();
    }
    if history.last().is_some_and(|last| last.0 == addr.0) {
        *ix = history.len().saturating_sub(1);
        return;
    }
    history.push(addr);
    *ix = history.len() - 1;
}

/// Move one step in the history; `forward` is `true` for forward.
fn step_history(history: &mut [Address], ix: &mut usize, forward: bool) -> Option<Address> {
    if forward {
        if *ix + 1 >= history.len() {
            return None;
        }
        *ix += 1;
    } else {
        if *ix == 0 {
            return None;
        }
        *ix -= 1;
    }
    history.get(*ix).copied()
}

/// Pseudo-C of the function containing `at`, as `(address, line)` rows.
///
/// `pseudocode_l2` falls back to the raw listing when the function is not in
/// the analysed set, so this always yields something to show.
/// Stack-slot offset named by a generated `var_<hex>` / `var_n<hex>` token.
///
/// The `n` form is the printer's negative offset below the frame pointer; the
/// decompiler's `apply_user_var_names` uses the same spelling.
fn parse_var_slot_token(token: &str) -> Option<i64> {
    if let Some(hex) = token.strip_prefix("var_n") {
        if !hex.is_empty() && hex.chars().all(|ch| ch.is_ascii_hexdigit()) {
            return i64::from_str_radix(hex, 16).ok().map(|offset| -offset);
        }
        return None;
    }
    let hex = token.strip_prefix("var_")?;
    if hex.is_empty() || !hex.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return None;
    }
    i64::from_str_radix(hex, 16).ok()
}

/// Product default: the Kuna backend when built with the default `kuna`
/// feature. Unit tests keep the built-in backend unless they opt in, so the
/// existing ReCraft-specific assertions remain meaningful. `RECRAFT_BACKEND=recraft`
/// (or `RECRAFT_KUNA_BACKEND=0`) forces the built-in backend at runtime.
fn default_kuna_backend() -> bool {
    #[cfg(feature = "kuna")]
    {
        if cfg!(test) {
            return false;
        }
        if std::env::var("RECRAFT_BACKEND").is_ok_and(|value| {
            value.eq_ignore_ascii_case("recraft") || value.eq_ignore_ascii_case("builtin")
        }) {
            return false;
        }
        if std::env::var("RECRAFT_KUNA_BACKEND").is_ok_and(|value| value == "0") {
            return false;
        }
        true
    }
    #[cfg(not(feature = "kuna"))]
    {
        false
    }
}
fn pseudo_for_backend(
    session: &mut Session,
    at: Address,
    lang: Lang,
    kuna: bool,
    cache: &mut std::collections::HashMap<u64, PseudoBody>,
) -> PseudoBody {
    #[cfg(feature = "kuna")]
    if kuna {
        if let Some(cached) = cache.get(&at.0) {
            return cached.clone();
        }
        let body = kuna_pseudo_for(session, at, lang);
        cache.insert(at.0, body.clone());
        return body;
    }
    let _ = (kuna, cache);
    pseudo_for(session, at, lang)
}

#[cfg(feature = "kuna")]
struct KunaWork {
    function_start: u64,
    function_end: Option<u64>,
    function_name: Option<String>,
    image: Vec<u8>,
    directives: Vec<String>,
    local_hints: recraft_kuna_decomp::KunaLocalHints,
}

#[cfg(feature = "kuna")]
fn kuna_error_body(function_start: u64, lang: Lang, zh: String, en: String) -> PseudoBody {
    PseudoBody {
        rows: vec![(function_start, pick_owned(lang, zh, en))],
        literals: Vec::new(),
        title: format!("sub_{:X} [Kuna]", function_start),
        symbols: Vec::new(),
        tokens: Vec::new(),
        rejected: Vec::new(),
    }
}

#[cfg(feature = "kuna")]
fn kuna_placeholder_body(target: u64, lang: Lang) -> PseudoBody {
    kuna_error_body(
        target,
        lang,
        "// Kuna 正在反编译…".to_owned(),
        "// Kuna decompiling…".to_owned(),
    )
}

#[cfg(feature = "kuna")]
fn kuna_prepare(session: &Session, at: Address) -> Result<KunaWork, (u64, String)> {
    let function = session.functions().ok().and_then(|functions| {
        functions
            .into_iter()
            .find(|function| at.0 >= function.start.0 && at.0 < function.end.0)
    });
    let function_start = function
        .as_ref()
        .map(|function| function.start)
        .unwrap_or(at);
    let function_end = function.as_ref().map(|function| function.end.get());
    let function_name = session.name_at(function_start).ok().flatten();
    let image_len = session.image_len();
    let mut image = Vec::new();
    let mut offset = 0u64;
    while offset < image_len {
        let chunk_len = (image_len - offset).min(1 << 20) as usize;
        match session.project().read_image(offset, chunk_len) {
            Ok(bytes) if !bytes.is_empty() => {
                offset += bytes.len() as u64;
                image.extend_from_slice(&bytes);
            }
            Ok(_) => break,
            Err(error) => {
                return Err((function_start.0, format!("cannot read the image: {error}")));
            }
        }
    }
    // The view renders Pseudo comments itself as a trailing overlay, so Kuna
    // code must not also embed them as block comments above the row.
    let directives =
        recraft_kuna_decomp::session_directives_for_view(session, function_start.get());
    let local_hints = recraft_kuna_decomp::session_local_hints(session, function_start.get());
    Ok(KunaWork {
        function_start: function_start.get(),
        function_end,
        function_name,
        image,
        directives,
        local_hints,
    })
}

#[cfg(feature = "kuna")]
fn kuna_finish(work: KunaWork, lang: Lang) -> Result<PseudoBody, String> {
    let function_start = work.function_start;
    match recraft_kuna_decomp::decompile_image_bytes_with_hints(
        &work.image,
        work.function_start,
        work.function_end,
        work.function_name.as_deref(),
        &work.directives,
        &work.local_hints,
    ) {
        Ok(function) => {
            if let Some(error) = &function.error {
                return Ok(kuna_error_body(
                    function_start,
                    lang,
                    format!("// Kuna 反编译失败：{error}"),
                    format!("// Kuna decompilation failed: {error}"),
                ));
            }
            let code = function.code.unwrap_or_default();
            let rows = code
                .lines()
                .enumerate()
                .map(|(index, text)| {
                    let line = index + 1;
                    let addr = function
                        .line_mappings
                        .iter()
                        .find(|mapping| mapping.line == line)
                        .and_then(|mapping| {
                            // A line whose first address is the function start
                            // would collide with the signature/unmapped rows in
                            // the trailing-comment overlay; prefer another
                            // address from this line's own mapping.
                            mapping
                                .addresses
                                .iter()
                                .copied()
                                .find(|address| *address != function_start)
                                .or_else(|| mapping.addresses.first().copied())
                        })
                        .unwrap_or(function_start);
                    (addr, text.to_owned())
                })
                .collect();
            let symbols: Vec<PseudoSymbol> = function
                .symbols
                .iter()
                .map(|symbol| PseudoSymbol {
                    display_name: symbol.display_name.clone(),
                    variable: symbol.variable,
                    binding: symbol.recraft.as_ref().map(|binding| match binding {
                        recraft_kuna_decomp::ReCraftVarRef::Stack { offset } => {
                            PseudoBinding::Stack { offset: *offset }
                        }
                        recraft_kuna_decomp::ReCraftVarRef::Local { original } => {
                            PseudoBinding::Local {
                                original: original.clone(),
                            }
                        }
                    }),
                    native_key: symbol.native_key.clone(),
                })
                .collect();
            let tokens = kuna_pseudo_tokens(&code, &function.tokens, &symbols);
            Ok(PseudoBody {
                rows,
                literals: Vec::new(),
                title: format!("{} [Kuna]", function.name),
                symbols,
                tokens,
                rejected: function.injection.rejected.clone(),
            })
        }
        Err(error) => Err(error),
    }
}

#[cfg(feature = "kuna")]
fn kuna_token_span(line: &str, column: usize, length: usize, text: &str) -> Option<(usize, usize)> {
    if !text.is_empty()
        && let Some(end) = column.checked_add(length)
        && end <= line.len()
        && line.is_char_boundary(column)
        && line.is_char_boundary(end)
        && &line[column..end] == text
    {
        return Some((column, end));
    }
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let start = chars
        .get(column)
        .map(|(index, _)| *index)
        .or_else(|| (column == chars.len()).then_some(line.len()))?;
    let end_index = column.checked_add(length)?;
    let end = chars
        .get(end_index)
        .map(|(index, _)| *index)
        .or_else(|| (end_index == chars.len()).then_some(line.len()))?;
    (start <= end && &line[start..end] == text).then_some((start, end))
}

/// Convert Kuna's variable tokens into byte spans in the raw rows. Parameters
/// in some functions carry no variable index, so a token whose text uniquely
/// names one symbol is accepted as that symbol's occurrence.
#[cfg(feature = "kuna")]
fn kuna_pseudo_tokens(
    code: &str,
    tokens: &[recraft_kuna_decomp::KunaToken],
    symbols: &[PseudoSymbol],
) -> Vec<PseudoToken> {
    let lines: Vec<&str> = code.lines().collect();
    let mut out = Vec::new();
    for token in tokens {
        if token.kind != "Variable" {
            continue;
        }
        let symbol = match token.variable {
            Some(variable) => match symbols
                .iter()
                .position(|symbol| symbol.variable == variable && symbol.display_name == token.text)
            {
                Some(index) => Some(index),
                None => continue,
            },
            None => {
                let mut matching = symbols
                    .iter()
                    .enumerate()
                    .filter(|(_, symbol)| symbol.display_name == token.text);
                match (matching.next(), matching.next()) {
                    (Some((index, _)), None) => Some(index),
                    _ => None,
                }
            }
        };
        let Some(line) = token.line.checked_sub(1).and_then(|index| lines.get(index)) else {
            continue;
        };
        let Some((byte_start, byte_end)) =
            kuna_token_span(line, token.column, token.length, &token.text)
        else {
            continue;
        };
        out.push(PseudoToken {
            line: token.line,
            byte_start,
            byte_end,
            text: token.text.clone(),
            symbol,
        });
    }
    out
}

/// Apply a variable rename to the raw Kuna rows using the token spans. This is
/// the instant path: it changes declarations and every use of this exact
/// variable without touching a string or another same-named symbol. Positions
/// of later tokens on the same line are shifted when the new name changes the
/// byte length, so a second rename can use the updated token table too.
#[cfg(feature = "kuna")]
fn rename_kuna_tokens(
    rows: &[(u64, String)],
    tokens: &[PseudoToken],
    target: KunaRenameTarget,
    from: &str,
    to: &str,
) -> Option<KunaRowRename> {
    let mut texts: Vec<String> = rows.iter().map(|(_, text)| text.clone()).collect();
    let mut updated = tokens.to_vec();
    let targets: Vec<usize> = match target {
        KunaRenameTarget::Local(symbol) => {
            let indices: Vec<usize> = updated
                .iter()
                .enumerate()
                .filter(|(_, token)| token.symbol == Some(symbol))
                .map(|(index, _)| index)
                .collect();
            if indices.is_empty() || indices.iter().any(|&index| updated[index].text != from) {
                return None;
            }
            indices
        }
        KunaRenameTarget::Global => updated
            .iter()
            .enumerate()
            .filter(|(_, token)| token.symbol.is_none() && token.text == from)
            .map(|(index, _)| index)
            .collect(),
    };
    if targets.is_empty() {
        return None;
    }
    let mut per_line: std::collections::BTreeMap<usize, Vec<usize>> = Default::default();
    for &index in &targets {
        per_line.entry(updated[index].line).or_default().push(index);
    }
    for (line_no, indices) in per_line {
        let line_index = line_no.checked_sub(1)?;
        let original = texts.get(line_index)?.clone();
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        for &index in &indices {
            let token = &updated[index];
            if token.byte_start > token.byte_end
                || token.byte_end > original.len()
                || !original.is_char_boundary(token.byte_start)
                || !original.is_char_boundary(token.byte_end)
                || &original[token.byte_start..token.byte_end] != from
            {
                return None;
            }
            ranges.push((token.byte_start, token.byte_end));
        }
        ranges.sort_unstable();
        for pair in ranges.windows(2) {
            if pair[0].1 > pair[1].0 {
                return None;
            }
        }
        let new_len = to.len();
        let mut new_text = original.clone();
        for &(start, end) in ranges.iter().rev() {
            new_text.replace_range(start..end, to);
        }
        let deltas: Vec<(usize, isize)> = ranges
            .iter()
            .map(|&(start, end)| (end, new_len as isize - (end - start) as isize))
            .collect();
        for (token_index, token) in updated
            .iter_mut()
            .enumerate()
            .filter(|(_, token)| token.line == line_no)
        {
            let old_start = token.byte_start;
            let old_len = token.byte_end.saturating_sub(old_start);
            let shift: isize = deltas
                .iter()
                .filter(|(end, _)| *end <= old_start)
                .map(|(_, delta)| *delta)
                .sum();
            let new_start = old_start as isize + shift;
            if new_start < 0 {
                return None;
            }
            token.byte_start = new_start as usize;
            if targets.contains(&token_index) {
                token.byte_end = token.byte_start + new_len;
                token.text = to.to_owned();
            } else {
                token.byte_end = token.byte_start + old_len;
            }
        }
        texts[line_index] = new_text;
    }
    let rows = rows
        .iter()
        .zip(texts)
        .map(|((addr, _), text)| (*addr, text))
        .collect();
    Some((rows, updated))
}

#[cfg(feature = "kuna")]
fn rows_mention_identifier(rows: &[(u64, String)], ident: &str) -> bool {
    if ident.is_empty() {
        return false;
    }
    rows.iter().any(|(_, text)| {
        let code = text.split("//").next().unwrap_or(text);
        let boundary = |ch: char| ch == '_' || ch.is_alphanumeric();
        let mut from = 0usize;
        while let Some(offset) = code[from..].find(ident) {
            let start = from + offset;
            let end = start + ident.len();
            let before = code[..start].chars().next_back();
            let after = code[end..].chars().next();
            if !before.is_some_and(boundary) && !after.is_some_and(boundary) {
                return true;
            }
            from = end;
            if from >= code.len() {
                break;
            }
        }
        false
    })
}

/// Kuna's default data/function labels carry their virtual address in the name
/// (`dat_1400183a0`, `byte_140018380`, `sub_140001000`, ...).
#[cfg(feature = "kuna")]
fn kuna_default_symbol_address(name: &str) -> Option<Address> {
    let lower = name.to_ascii_lowercase();
    for prefix in [
        "dat_", "data_", "byte_", "word_", "dword_", "qword_", "asc_", "off_", "unk_", "sub_",
        "loc_", "s_", "u_", "code_",
    ] {
        if let Some(hex) = lower.strip_prefix(prefix)
            && !hex.is_empty()
            && hex.chars().all(|ch| ch.is_ascii_hexdigit())
            && let Ok(address) = u64::from_str_radix(hex, 16)
        {
            return Some(Address::new(address));
        }
    }
    None
}

#[cfg(feature = "kuna")]
fn start_kuna_job(session: &Session, at: Address, lang: Lang) -> KunaJob {
    let path = session.path().to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // Reading the image, collecting project directives and running the
        // built-in L2 pass for bindings all took long enough to freeze the UI
        // thread (tens to hundreds of ms on real functions). Do the whole
        // preparation on this worker with its own read connection.
        let result = (|| {
            let session = Session::open(&path)
                .map_err(|error| format!("cannot open the project: {error}"))?;
            match kuna_prepare(&session, at) {
                Ok(work) => kuna_finish(work, lang),
                Err((_, error)) => Err(error),
            }
        })();
        let _ = tx.send(result);
    });
    KunaJob { target: at.0, rx }
}

#[cfg(feature = "kuna")]
fn kuna_pseudo_for(session: &mut Session, at: Address, lang: Lang) -> PseudoBody {
    match kuna_prepare(session, at) {
        Ok(work) => match kuna_finish(work, lang) {
            Ok(body) => body,
            Err(error) => kuna_error_body(
                at.0,
                lang,
                format!("// Kuna 反编译失败：{error}"),
                format!("// Kuna decompilation failed: {error}"),
            ),
        },
        Err((function_start, error)) => kuna_error_body(
            function_start,
            lang,
            format!("// Kuna 读取镜像失败：{error}"),
            format!("// Kuna could not read the image: {error}"),
        ),
    }
}

fn pseudo_for(session: &mut Session, at: Address, lang: Lang) -> PseudoBody {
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
        Ok(code) => PseudoBody {
            rows: code
                .lines
                .iter()
                .map(|line| (line.addr.0, line.text.clone()))
                .collect(),
            literals: code.literals,
            title: format!("sub_{:X}", function_start.0),
            symbols: Vec::new(),
            tokens: Vec::new(),
            rejected: Vec::new(),
        },
        Err(error) => PseudoBody {
            rows: Vec::new(),
            literals: Vec::new(),
            title: pick_owned(
                lang,
                format!("反编译失败：{error}"),
                format!("Decompilation failed: {error}"),
            ),
            symbols: Vec::new(),
            tokens: Vec::new(),
            rejected: Vec::new(),
        },
    }
}

/// The Decompile view's own comment slot (`CommentKind::Pseudo`) for the
/// function whose body is about to be shown. A function's range is used so
/// comments on addresses the decompiler no longer emits are kept as orphan
/// rows; a raw-listing fallback has no function record, so the span its rows
/// cover is the range.
fn pseudo_comments_for(
    session: &Session,
    at: Address,
    rows: &[(u64, String)],
) -> std::collections::BTreeMap<u64, String> {
    let function = session.functions().ok().and_then(|functions| {
        functions
            .into_iter()
            .find(|function| at.0 >= function.start.0 && at.0 < function.end.0)
    });
    let range = function
        .map(|function| recraft_common::AddressRange::new(function.start, function.end))
        .or_else(|| {
            let first = rows.first()?.0;
            let last = rows.last()?.0;
            Some(recraft_common::AddressRange::new(
                Address::new(first),
                Address::new(last.saturating_add(1)),
            ))
        });
    range
        .and_then(|range| {
            session
                .comments_in(range, recraft_core::CommentKind::Pseudo)
                .ok()
        })
        .map(|comments| {
            comments
                .into_iter()
                .map(|(addr, text)| (addr.0, text))
                .collect()
        })
        .unwrap_or_default()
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

/// The strings the listing resolves literals with (`lea rcx, aEnterFlag`), read
/// as the Strings pane's rows: IDA's address / length / type / text columns plus
/// the segment each address sits in.
fn read_strings(session: &Session) -> Vec<StringRow> {
    let rows: Vec<StringEntry> = session.strings().unwrap_or_default();
    // User edits live beside the derived table: a text override replaces the decoded
    // bytes, and hidden rows are already filtered out by `Session::strings`.
    let overrides: std::collections::HashMap<u64, recraft_core::StringOverride> = session
        .string_overrides()
        .unwrap_or_default()
        .into_iter()
        .map(|(addr, entry)| (addr.get(), entry))
        .collect();
    rows.into_iter()
        .filter_map(|entry| {
            let edit = overrides.get(&entry.addr.0);
            let text = edit
                .and_then(|edit| edit.text.clone())
                .or_else(|| session.string_at(entry.addr).ok().flatten())?;
            Some(StringRow {
                addr: entry.addr.0,
                segment: session
                    .segment_containing(entry.addr)
                    .map(|segment| segment.name.clone())
                    .unwrap_or_default(),
                len: entry.len,
                enc: entry.enc,
                text,
                overridden: edit.is_some_and(|edit| edit.text.is_some()),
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
fn graph_for(session: &mut Session, at: Address, lang: Lang) -> Arc<crate::graph::GraphData> {
    let function = session.functions().ok().and_then(|functions| {
        functions
            .into_iter()
            .find(|function| at.0 >= function.start.0 && at.0 < function.end.0)
    });
    let Some(function) = function else {
        return Arc::new(crate::graph::GraphData::default());
    };
    match recraft_analysis::build_cfg(session, function.start, function.end) {
        Ok(cfg) => Arc::new(crate::graph::layout(&cfg, lang)),
        Err(_) => Arc::new(crate::graph::GraphData::default()),
    }
}
/// Push pseudo-C rows into the pane view (kept free so callers can hold the
/// session borrow while reading the other fields).
fn sync_pseudo(
    view: &Entity<crate::pseudo::PseudoView>,
    rows: Arc<Vec<(u64, String)>>,
    comments: std::collections::BTreeMap<u64, String>,
    literals: Vec<(String, Address)>,
    title: String,
    extras: PseudoExtras<'_>,
    cx: &mut Context<Workspace>,
) {
    view.update(cx, |view, cx| {
        view.replace(rows, comments, literals, title, cx);
        if let Some(lookup) = extras.comment_lookup {
            view.set_comment_lookup(lookup);
        }
        if let Some(symbols) = extras.kuna_symbols {
            view.set_explicit_locals(
                symbols
                    .iter()
                    .map(|symbol| symbol.display_name.clone())
                    .collect(),
                cx,
            );
        }
    });
}

/// A concise warning for user-data directives (`name`/`type`/`comment`) that
/// Kuna did not accept. Structural collisions such as ELF `data-name` entries
/// are deliberately left out: they are harmless and would only add noise.
#[cfg_attr(not(feature = "kuna"), allow(dead_code))]
fn rejected_user_directives(rejected: &[String]) -> Option<(String, String)> {
    let user: Vec<&str> = rejected
        .iter()
        .map(|line| line.trim_start())
        .filter(|line| {
            line.starts_with("name ") || line.starts_with("type ") || line.starts_with("comment ")
        })
        .collect();
    let first = user.first()?;
    Some((
        format!("Kuna 未接受 {} 条用户数据指令（如：{first}）", user.len()),
        format!(
            "Kuna rejected {} user-data directive(s) (e.g. {first})",
            user.len()
        ),
    ))
}

/// Fold the still-streaming thinking block (always the last message) so the answer or the
/// tool row that follows is not pushed below a long reasoning pass.
fn fold_thinking(messages: &mut [AiMessage]) {
    if let Some(last) = messages
        .last_mut()
        .filter(|message| message.role == AiRole::Thinking)
    {
        last.open = false;
    }
}

/// Fold one worker event into the visible AI transcript.
///
/// `Reasoning` streams into a collapsible thinking block; `Delta` builds the streaming
/// answer bubble. `Answer` is the final snapshot of that same reply, so it replaces the
/// bubble's text instead of adding a second AI message. Returns true once the turn has
/// ended (`Answer` or `Error`).
fn apply_ai_event(messages: &mut Vec<AiMessage>, streaming: &mut bool, event: AiEvent) -> bool {
    match event {
        AiEvent::TurnStart => {
            fold_thinking(messages);
            *streaming = false;
            false
        }
        AiEvent::Reasoning(chunk) => {
            if chunk.is_empty() {
                return false;
            }
            if let Some(last) = messages
                .last_mut()
                .filter(|message| message.role == AiRole::Thinking)
            {
                last.text.push_str(&chunk);
                last.open = true;
            } else {
                messages.push(AiMessage {
                    role: AiRole::Thinking,
                    text: chunk,
                    open: true,
                });
            }
            false
        }
        AiEvent::Delta(chunk) => {
            fold_thinking(messages);
            if chunk.is_empty() {
                return false;
            }
            if *streaming
                && let Some(last) = messages
                    .last_mut()
                    .filter(|message| message.role == AiRole::Assistant)
            {
                last.text.push_str(&chunk);
                return false;
            }
            messages.push(AiMessage {
                role: AiRole::Assistant,
                text: chunk,
                open: false,
            });
            *streaming = true;
            false
        }
        AiEvent::Retract => {
            fold_thinking(messages);
            if *streaming
                && messages
                    .last()
                    .is_some_and(|message| message.role == AiRole::Assistant)
            {
                messages.pop();
            }
            *streaming = false;
            false
        }
        AiEvent::Tool(line) => {
            fold_thinking(messages);
            *streaming = false;
            messages.push(AiMessage {
                role: AiRole::Tool,
                text: line,
                open: false,
            });
            false
        }
        AiEvent::Answer(answer) => {
            fold_thinking(messages);
            if *streaming
                && let Some(last) = messages
                    .last_mut()
                    .filter(|message| message.role == AiRole::Assistant)
            {
                last.text = answer;
                *streaming = false;
                return true;
            }
            *streaming = false;
            messages.push(AiMessage {
                role: AiRole::Assistant,
                text: answer,
                open: false,
            });
            true
        }
        AiEvent::Error(error) => {
            fold_thinking(messages);
            *streaming = false;
            messages.push(AiMessage {
                role: AiRole::System,
                text: error,
                open: false,
            });
            true
        }
    }
}

/// The AI worker: owns its own `Session` and the running conversation history.
fn spawn_ai_worker(
    project: std::path::PathBuf,
    questions: std::sync::mpsc::Receiver<AiQuestion>,
    events: std::sync::mpsc::Sender<AiEvent>,
    lang: Lang,
) {
    std::thread::spawn(move || {
        let mut session = match Session::open(&project) {
            Ok(session) => session,
            Err(error) => {
                let _ = events.send(AiEvent::Error(pick_owned(
                    lang,
                    format!("打开工程失败：{error}"),
                    format!("Failed to open the project: {error}"),
                )));
                return;
            }
        };
        let mut history = Vec::new();
        while let Ok(AiQuestion { text, thinking }) = questions.recv() {
            // Read the settings for every question: the settings window can save a new
            // provider, key, model or prompt between two questions of the same chat.
            let settings = recraft_ai::ProviderSettings::load();
            let system = recraft_ai::system_prompt(&settings, recraft_ai::PromptKind::Agent);
            let mut provider = recraft_ai::provider_from_settings(&settings);
            let mut on_event = |event: recraft_ai::AgentEvent| {
                let mapped = match event {
                    recraft_ai::AgentEvent::TurnStart => AiEvent::TurnStart,
                    recraft_ai::AgentEvent::Reasoning(text) => AiEvent::Reasoning(text),
                    recraft_ai::AgentEvent::Delta(text) => AiEvent::Delta(text),
                    recraft_ai::AgentEvent::Retract => AiEvent::Retract,
                    recraft_ai::AgentEvent::Tool { name, arguments } => {
                        AiEvent::Tool(format!("{name} {arguments}"))
                    }
                    recraft_ai::AgentEvent::Answer(answer) => AiEvent::Answer(answer),
                };
                let _ = events.send(mapped);
            };
            if let Err(error) = recraft_ai::run_agent_with_history_system_thinking(
                &mut session,
                provider.as_mut(),
                &mut history,
                &text,
                &system,
                4,
                thinking,
                &mut on_event,
            ) {
                let _ = events.send(AiEvent::Error(format!("{error}")));
            }
        }
    });
}

/// Editable struct being created in the Structs pane.
#[derive(Clone, Debug, Default)]
pub struct StructDraft {
    pub name: String,
    pub size: String,
    pub field_offset: String,
    pub field_kind: String,
    pub field_name: String,
    pub fields: Vec<recraft_core::StructField>,
    pub focus: usize,
}

impl StructDraft {
    pub fn with_defaults() -> Self {
        Self {
            size: "16".to_owned(),
            field_kind: "u32".to_owned(),
            ..Self::default()
        }
    }

    /// Turn the text fields into a `StructDef`, or explain what is missing.
    pub fn build(&self, lang: Lang) -> Result<recraft_core::StructDef, String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err(pick_owned(
                lang,
                "结构体名不能为空".to_owned(),
                "The struct name is empty".to_owned(),
            ));
        }
        let size: u64 = self.size.trim().parse().map_err(|_| {
            pick_owned(
                lang,
                "大小必须是数字".to_owned(),
                "The size must be a number".to_owned(),
            )
        })?;
        if size == 0 {
            return Err(pick_owned(
                lang,
                "大小必须大于 0".to_owned(),
                "The size must be greater than 0".to_owned(),
            ));
        }
        let def = recraft_core::StructDef {
            name: name.to_owned(),
            size,
            fields: self.fields.clone(),
        };
        def.validate().map_err(|error| error.to_string())
    }

    /// Parse the pending field row and append it.
    pub fn push_field(&mut self, lang: Lang) -> Result<(), String> {
        let offset: u64 = self.field_offset.trim().parse().map_err(|_| {
            pick_owned(
                lang,
                "偏移必须是数字".to_owned(),
                "The offset must be a number".to_owned(),
            )
        })?;
        let kind = self.field_kind.trim();
        let name = self.field_name.trim();
        if name.is_empty() {
            return Err(pick_owned(
                lang,
                "字段名不能为空".to_owned(),
                "The field name is empty".to_owned(),
            ));
        }
        self.fields.push(recraft_core::StructField {
            offset,
            name: name.to_owned(),
            kind: kind.to_owned(),
        });
        self.field_offset.clear();
        self.field_name.clear();
        Ok(())
    }
}

/// Edit one slot of the struct form (`0..=4`); the field row is three slots.
pub fn edit_struct_field(draft: &mut StructDraft, typed: Option<&str>, backspace: bool) {
    let slot = match draft.focus {
        0 => &mut draft.name,
        1 => &mut draft.size,
        2 => &mut draft.field_offset,
        3 => &mut draft.field_kind,
        _ => &mut draft.field_name,
    };
    if backspace {
        slot.pop();
    } else if let Some(text) = typed {
        slot.push_str(text);
    }
}

/// Segment name and in-segment offset for `addr` (``("?", 0)`` when unmapped).
fn segment_of(segments: &[recraft_core::Segment], addr: u64) -> (String, u64) {
    for segment in segments {
        if addr >= segment.range.start.0 && addr < segment.range.end.0 {
            return (segment.name.clone(), addr - segment.range.start.0);
        }
    }
    ("?".to_owned(), 0)
}

/// IDA-style function rows: name, segment, offset inside it, length.
fn function_rows(session: &Session) -> Vec<(u64, String)> {
    let segments = session.segments().to_vec();
    session
        .functions_named()
        .unwrap_or_default()
        .into_iter()
        .map(|(function, name)| {
            let label = name.unwrap_or_else(|| format!("sub_{:X}", function.start.0));
            let (segment, offset) = segment_of(&segments, function.start.0);
            let len = function.end.0.saturating_sub(function.start.0);
            (
                function.start.0,
                // Compact so the four columns fit a 380px pane: name, seg+off, len.
                format!("{label} {segment}+{offset:x} {len:x}"),
            )
        })
        .collect()
}

/// Function that owns `addr`, or the function starting at it. The exact-start arm
/// keeps a saved address usable even for a zero-length record.
fn owning_function_start(session: &Session, addr: u64) -> Option<Address> {
    session.functions().ok()?.into_iter().find_map(|function| {
        (function.start.0 == addr || (function.start.0 <= addr && addr < function.end.0))
            .then_some(function.start)
    })
}

/// Where a completed analysis pass should leave the listing.
///
/// Prefer the program's `main` (including Go's `main.main`, which is how the Go symbol
/// table spells it). Programs without a recognised `main` — DLLs and binaries whose
/// startup signature is unknown — fall back to the image entry point, which ReCraft
/// labels `start` (or `DllEntryPoint` for a DLL) when the import creates its names.
fn analysis_landing(session: &Session) -> Address {
    session
        .functions_named()
        .unwrap_or_default()
        .into_iter()
        .find_map(|(function, name)| {
            matches!(name.as_deref(), Some("main" | "main.main")).then_some(function.start)
        })
        .unwrap_or_else(|| session.entry_point())
}

// ---------------------------------------------------------------- xref helpers --

/// The address IDA's `X` asks about: the item under the cursor.
///
/// IDA's action is "jump to xref to operand": the string or global an instruction
/// loads, or the callee of a call. Only when the line names nothing (a plain register
/// move, a `ret`) does the instruction's own address stand in.
fn operand_target(session: &Session, addr: Address) -> Address {
    let Ok(Some(insn)) = session.decoded_at(addr) else {
        return addr;
    };
    // Everything the instruction's operands name as data: direct/RIP-relative memory,
    // an indexed table base, and address-wide immediates (`push offset aHint` on x86, or
    // `mov qword ptr [rsp+…], offset asc_…`). The decoder already filters the operand
    // kinds; only addresses inside the mapped image count.
    for value in insn.data_operand_addresses() {
        let target = Address::new(value);
        if target.get() != 0 && target != addr && session.segment_containing(target).is_some() {
            return target;
        }
    }
    if let Some(target) = insn.branch_target
        && session.segment_containing(target).is_some()
    {
        return target;
    }
    addr
}

/// The window title's name for `target`: the symbol the decompile view resolved, the
/// project's name, IDA's code spelling (`main`, `sub_140001170`), or the raw address
/// for unnamed data.
fn xref_title_name(
    session: &Session,
    functions: &[recraft_core::FunctionInfo],
    target: Address,
    resolved: Option<&str>,
) -> String {
    if let Some(name) = resolved {
        return name.to_owned();
    }
    if let Ok(Some(name)) = session.name_at(target) {
        return name;
    }
    if let Ok(label) = recraft_core::site_label(session, functions, target)
        && !label.contains(':')
    {
        return label;
    }
    format!("{:016X}", target.0)
}

/// Symbol the decompile row at `addr` names, in reading order.
///
/// The GPUI pseudocode has a row cursor, not a character caret, so "the name under
/// the cursor" becomes "the first name on the row the project knows": a function, a
/// global, an import, a printed `0x…` address or an IDA-style auto name (`sub_…`,
/// `loc_…`). A string literal never reaches this path: the pane resolves it first.
fn pseudo_symbol_at(
    pseudo: &[(u64, String)],
    session: &Session,
    addr: Address,
) -> Option<(Address, String)> {
    let text = pseudo
        .iter()
        .find(|(row, _)| *row == addr.0)
        .map(|(_, text)| text.as_str())?;
    for token in pseudo_identifiers(text) {
        if let Ok(Some(found)) = session.addr_of_name(token)
            && found != addr
        {
            return Some((found, token.to_owned()));
        }
        if let Some(found) = crate::pseudo::labelled_address(token)
            && found != addr
            && session.segment_containing(found).is_some()
        {
            return Some((found, token.to_owned()));
        }
        if let Some(found) = crate::pseudo::pseudo_address_literal(token)
            && found != addr
            && session.segment_containing(found).is_some()
        {
            return Some((found, token.to_owned()));
        }
    }
    None
}

/// Identifiers of a C row, in order (`sub_140001170`, `v1`, `0x140036648`).
fn pseudo_identifiers(text: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut start = None;
    for (index, ch) in text.char_indices() {
        let identifier = ch.is_ascii_alphanumeric() || ch == '_';
        match (identifier, start) {
            (true, None) => start = Some(index),
            (false, Some(begin)) => {
                tokens.push(&text[begin..index]);
                start = None;
            }
            _ => {}
        }
    }
    if let Some(begin) = start {
        tokens.push(&text[begin..]);
    }
    tokens
}

/// IDA renders a `.pdata` entry as `RUNTIME_FUNCTION <rva begin, rva end, rva unwind>`.
fn runtime_function_text(session: &Session, entry: recraft_core::PdataEntry) -> String {
    let label = |addr: Address| {
        session
            .name_at(addr)
            .ok()
            .flatten()
            .unwrap_or_else(|| format!("loc_{:x}", addr.get()))
    };
    format!(
        "RUNTIME_FUNCTION <rva {}, rva {}, rva {}>",
        label(entry.begin),
        label(entry.end),
        label(entry.unwind)
    )
}

/// Text of the other end of a reference: the instruction, the stored string, or a
/// short data preview.
fn xref_site_text(session: &mut Session, addr: Address) -> String {
    // The site of a code reference is an instruction; a data address is not
    // disassembled, because decoding its bytes would invent an instruction that is
    // not there. The segment's permission is the test the listing uses too.
    if session
        .segment_containing(addr)
        .is_some_and(|segment| segment.perm.is_executable())
        && let Ok(lines) = session.disasm(addr, 1)
        && let Some(line) = lines.first()
    {
        return format!("{} {}", line.mnemonic, line.operands)
            .trim_end()
            .to_owned();
    }
    if let Ok(Some(text)) = session.string_at(addr) {
        return format!("db {}", quote_literal(&text, 64));
    }
    let mut bytes = [0u8; 8];
    let Ok(read) = session.read_at(addr, &mut bytes) else {
        return String::new();
    };
    if read == 0 {
        return String::new();
    }
    format!(
        "db {}",
        bytes[..read]
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect::<Vec<_>>()
            .join(" ")
    )
}

/// `'text'`, escaped and elided the way the listing prints a literal.
fn quote_literal(text: &str, max_chars: usize) -> String {
    let escaped = text
        .replace('\\', "\\\\")
        .replace('\'', "\\'")
        .replace(['\r', '\n'], " ");
    format!("'{}'", elide_chars(&escaped, max_chars))
}

/// Shorten `text` to `max_chars` characters, ending in `…` when it was cut.
fn elide_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Compose the question actually sent: the attached selection goes first, as in egui.
pub fn ai_prompt(question: &str, selection: Option<&str>, attach: bool, lang: Lang) -> String {
    match (attach, selection) {
        (true, Some(selection)) if !selection.is_empty() => pick_owned(
            lang,
            format!("选中内容：{selection}\n\n{question}"),
            format!("Selection:\n{selection}\n\n{question}"),
        ),
        _ => question.to_owned(),
    }
}

/// One coloured span of the address-space navigation band (ADR-018 P1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavKind {
    /// Executable segment: instructions.
    Instruction,
    /// Readable but not executable: data.
    Data,
    /// Neither: unexplored.
    Unexplored,
}

/// Everything the band needs, computed once per load.
#[derive(Clone, Debug, Default)]
pub struct NavModel {
    pub base: u64,
    pub end: u64,
    pub segments: Vec<(u64, u64, NavKind)>,
    /// Discovered function ranges (upper strip).
    pub functions: Vec<(u64, u64)>,
    /// Import thunks (IAT slots) drawn as ticks.
    pub externals: Vec<u64>,
}

impl NavModel {
    /// True when there is an address space to draw.
    pub fn is_empty(&self) -> bool {
        self.end <= self.base
    }

    /// Fraction (0..=1) of the band where `addr` sits.
    pub fn position(&self, addr: u64) -> f32 {
        let span = (self.end.saturating_sub(self.base)) as f32;
        if span <= 0.0 {
            return 0.0;
        }
        ((addr.saturating_sub(self.base) as f32) / span).clamp(0.0, 1.0)
    }
}

/// Build the band model from the session: segments by permission, functions, imports.
pub fn nav_model(
    session: &Session,
    functions: &[(u64, String)],
    imports: &[(u64, String)],
) -> NavModel {
    let segments = session.segments();
    let base = segments
        .iter()
        .map(|segment| segment.range.start.0)
        .min()
        .unwrap_or(0);
    let end = segments
        .iter()
        .map(|segment| segment.range.end.0)
        .max()
        .unwrap_or(base + 1);
    let mut model = NavModel {
        base,
        end: end.max(base + 1),
        ..NavModel::default()
    };
    for segment in segments {
        let kind = if segment.perm.is_executable() {
            NavKind::Instruction
        } else if segment.perm.is_readable() {
            NavKind::Data
        } else {
            NavKind::Unexplored
        };
        model
            .segments
            .push((segment.range.start.0, segment.range.end.0, kind));
    }
    // Function ranges come from the listing rows: the row text carries the length.
    for (addr, text) in functions {
        if let Some(len) = parse_length(text) {
            model.functions.push((*addr, addr.saturating_add(len)));
        }
    }
    model.externals = imports.iter().map(|(addr, _)| *addr).collect();
    model
}

/// The `len` written by `function_rows` as the last hex column.
fn parse_length(text: &str) -> Option<u64> {
    let last = text.split_whitespace().last()?;
    u64::from_str_radix(last, 16).ok().filter(|len| *len > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;

    /// The notepad fixture is shared by many ignored tests: edit a copy so a failed
    /// test cannot leave a probe string in it.
    fn copy_notepad_fixture() -> Option<std::path::PathBuf> {
        let source = std::path::Path::new("../../.tmp/w3-notepad.rcraft");
        if !source.exists() {
            return None;
        }
        let target = std::env::temp_dir().join(format!(
            "recraft-strings-{}-{}.rcraft",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|time| time.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_file(&target);
        std::fs::copy(source, &target).ok()?;
        Some(target)
    }

    /// Drive the worker until one full analysis pass has landed in the workspace.
    fn wait_for_analysis(cx: &mut TestAppContext, workspace: &Entity<Workspace>) {
        for _ in 0..500 {
            if !cx.update(|cx| workspace.read(cx).analysis_running()) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            cx.update(|cx| workspace.update(cx, |workspace, cx| workspace.poll_analysis(cx)));
        }
        panic!("the analysis should finish within the polling window");
    }

    /// A fresh analysed copy of the CI-built corpus fixture.
    fn analyzed_corpus_project(tag: &str) -> std::path::PathBuf {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/x64/corpus.exe");
        let bytes =
            std::fs::read(&fixture).expect("corpus.exe fixture (run corpus/build.ps1 first)");
        analyzed_binary_project(tag, &bytes)
    }

    fn analyzed_binary_project(tag: &str, bytes: &[u8]) -> std::path::PathBuf {
        let project = std::env::temp_dir().join(format!(
            "recraft-last-function-{tag}-{}.rcraft",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&project);
        let mut session = Session::create(&project, bytes, &mut |_, _| {}, &|| false)
            .expect("create corpus project");
        let result = recraft_analysis::analyze(&mut session).expect("analyze corpus fixture");
        recraft_analysis::persist(&mut session, &result).expect("persist analysis");
        drop(session);
        project
    }

    #[cfg(feature = "kuna")]
    fn wait_for_kuna_result(cx: &mut TestAppContext, workspace: &Entity<Workspace>) -> bool {
        for _ in 0..1200 {
            let landed =
                cx.update(|cx| workspace.update(cx, |workspace, cx| workspace.poll_kuna(cx)));
            if landed {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    }

    #[cfg(feature = "kuna")]
    fn pseudo_texts(cx: &mut TestAppContext, workspace: &Entity<Workspace>) -> Vec<String> {
        cx.update(|cx| {
            workspace
                .read(cx)
                .pseudo_view
                .read_with(cx, |view, _| view.display_texts_for_test())
        })
    }

    #[cfg(feature = "kuna")]
    fn has_token(texts: &[String], token: &str) -> bool {
        texts.iter().any(|text| {
            text.split(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
                .any(|part| part == token)
        })
    }

    /// The reported bug: part of the window kept its Chinese after switching to
    /// English. The status lines are shown, not logged, so they follow the switch.
    #[gpui_kit::test]
    fn switching_language_retranslates_the_visible_status_lines(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        workspace.update(cx, |workspace, cx| {
            workspace.lang = Lang::Zh;
            workspace
                .lang_cell
                .store(Lang::Zh.code_u8(), std::sync::atomic::Ordering::Relaxed);
            workspace.mcp.status = McpStatus::NotStarted;
            workspace.ai.status = AiStatus::Ready;
            workspace.push_log("打开 /tmp/x.rcraft", "Opened /tmp/x.rcraft");
            workspace.clear_analysis_cache(cx);
            assert_eq!(workspace.status_text(Lang::Zh), "未打开工程");
            assert_eq!(workspace.mcp.status.text(Lang::Zh), "未启动");
            assert_eq!(workspace.ai.status.text(Lang::Zh), "就绪");
            assert_eq!(workspace.log_rows(Lang::Zh)[0].1, "打开 /tmp/x.rcraft");

            workspace.lang = Lang::En;
            workspace
                .lang_cell
                .store(Lang::En.code_u8(), std::sync::atomic::Ordering::Relaxed);
            workspace.clear_analysis_cache(cx);
            assert_eq!(workspace.status_text(Lang::En), "No project open");
            assert_eq!(workspace.mcp.status.text(Lang::En), "Not started");
            assert_eq!(workspace.ai.status.text(Lang::En), "Ready");
            // The log is stored per language: no line is left in the old one.
            assert_eq!(workspace.log_rows(Lang::En)[0].1, "Opened /tmp/x.rcraft");
        });
    }

    /// A fresh workspace has no project and no fabricated listing: the status slot
    /// that used to show a demo address stays empty until a session is opened.
    #[gpui_kit::test]
    fn empty_workspace_has_no_listing_and_no_cursor_status(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        cx.update(|cx| {
            let workspace = workspace.read(cx);
            assert!(!workspace.has_session());
            assert_eq!(workspace.lang, Lang::Zh, "first run defaults to Chinese");
            assert_eq!(workspace.status, "");
            assert_eq!(workspace.status_text(Lang::Zh), "未打开工程");
            assert_eq!(workspace.status_text(Lang::En), "No project open");
            assert_eq!(workspace.disasm.read(cx).len(), 0, "no demo rows");
            assert_eq!(workspace.cursor_status(cx), "", "no fake cursor row");
        });
    }

    /// End-to-end prototype write-back and undo on a local project (ignored in CI).

    #[test]
    #[ignore = "needs .tmp/w3-notepad.rcraft next to the crate"]
    fn prototype_round_trips_on_a_real_project() {
        let path = std::path::Path::new("../../.tmp/w3-notepad.rcraft");
        if !path.exists() {
            return;
        }
        let mut session = Session::open(path).expect("open project");
        let func = session.functions().expect("functions")[0].start;
        let before = session.prototype_at(func).expect("read prototype");
        session
            .execute(recraft_core::Command::SetPrototype {
                addr: func,
                text: Some("int zz_proto_probe(void)".to_owned()),
            })
            .expect("set prototype");
        assert_eq!(
            session.prototype_at(func).expect("read back").as_deref(),
            Some("int zz_proto_probe(void)")
        );
        session.undo().expect("undo");
        assert_eq!(session.prototype_at(func).expect("read after undo"), before);
    }
    /// Two connections on a local project: the second writer must be noticed.
    #[gpui_kit::test]
    #[ignore = "needs .tmp/w3-notepad.rcraft next to the crate"]
    fn external_writes_are_noticed(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        let path = std::path::Path::new("../../.tmp/w3-notepad.rcraft");
        if !path.exists() {
            return;
        }
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(path, cx)));
        let before = cx.update(|cx| workspace.read(cx).data_version);
        // A second connection commits a rename.
        let mut other = Session::open(path).expect("second connection");
        let func = other.functions().expect("functions")[0].start;
        let name = other
            .names()
            .expect("names")
            .into_iter()
            .find(|(addr, _)| addr.0 == func.0)
            .map(|(_, name)| name)
            .unwrap_or_default();
        other
            .execute(recraft_core::Command::Rename {
                addr: func,
                name: Some(name),
            })
            .expect("touch");
        drop(other);
        cx.update(|cx| {
            workspace.update(cx, |workspace, cx| workspace.check_external_changes(cx));
        });
        let after = cx.update(|cx| workspace.read(cx).data_version);
        assert_ne!(
            before, after,
            "data_version should change after another commit"
        );
    }

    /// First instruction whose memory operand names a stored string, with that string's
    /// address: the shape the report showed (`lea rcx, asc_1400183c0 ; "===…"`).
    fn first_instruction_naming_a_string(session: &Session) -> Option<(Address, Address)> {
        let mut budget = 20_000usize;
        for function in session.functions().ok()? {
            let mut at = function.start;
            while at < function.end && budget > 0 {
                let Ok(Some(insn)) = session.decoded_at(at) else {
                    break;
                };
                if let Some(target) = insn.direct_memory_address() {
                    let target = Address(target);
                    if session.string_at(target).is_ok_and(|text| text.is_some()) {
                        return Some((at, target));
                    }
                }
                budget -= 1;
                let next = insn.next_addr();
                if next.0 <= at.0 {
                    break;
                }
                at = next;
            }
        }
        None
    }

    /// The reported defect: double-clicking `lea rcx, asc_1400183c0` in the listing did
    /// nothing. Following the row must open the string's data rows (`db '…',0`), the way
    /// the pseudo-C view's double click does (ADR-016 recorded this as reported-but-unfixed;
    /// ignored in CI, it needs the local fixture).
    #[gpui_kit::test]
    #[ignore = "needs .tmp/w3-notepad.rcraft next to the crate"]
    fn following_a_lea_operand_opens_the_string_data(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let path = std::path::Path::new("../../.tmp/w3-notepad.rcraft");
        if !path.exists() {
            return;
        }
        let (site, target) = {
            let session = Session::open(path).expect("open project");
            first_instruction_naming_a_string(&session).expect("a string operand")
        };
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(path, cx)));
        cx.update(|cx| {
            workspace.update(cx, |workspace, cx| workspace.follow_operand(site, cx));
        });
        cx.update(|cx| {
            let workspace = workspace.read(cx);
            assert_eq!(
                workspace.anchor, target,
                "the jump lands on the string the operand names"
            );
            let row = workspace.disasm.read(cx).cursor_row_text();
            assert!(
                row.contains("db "),
                "the string renders as data rows, got {row:?}"
            );
        });
    }

    /// The reported defect: clicking `main` in the Functions pane jumps to it as
    /// the first loaded row, so wheel-up had nothing above it. The view must fetch
    /// the previous page and keep the cursor on `main`, not replace it.
    #[gpui_kit::test]
    #[ignore = "needs .tmp/crackme.rcraft next to the crate"]
    fn scrolling_up_from_main_reaches_earlier_rows(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let path = std::path::Path::new("../../.tmp/crackme.rcraft");
        if !path.exists() {
            return;
        }
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(path, cx)));
        let main = cx
            .update(|cx| {
                workspace
                    .read(cx)
                    .functions
                    .iter()
                    .find_map(|(addr, text)| {
                        (text.split_whitespace().next() == Some("main")).then_some(Address(*addr))
                    })
            })
            .expect("the crackme fixture defines main");
        let other = cx
            .update(|cx| {
                workspace
                    .read(cx)
                    .functions
                    .iter()
                    .map(|(addr, _)| Address(*addr))
                    .find(|addr| *addr != main)
            })
            .expect("a second function");
        cx.update(|cx| {
            workspace.update(cx, |workspace, cx| workspace.jump_to(other, cx));
            workspace.update(cx, |workspace, cx| workspace.jump_to(main, cx));
        });
        let (before_len, before_first) = cx.update(|cx| {
            let disasm = workspace.read(cx).disasm.read(cx);
            (disasm.len(), disasm.first_addr())
        });
        assert_eq!(
            before_first,
            Some(main),
            "the click loads main as the first row"
        );

        cx.update(|cx| {
            workspace.update(cx, |workspace, cx| workspace.extend_up(cx));
        });
        cx.update(|cx| {
            let disasm = workspace.read(cx).disasm.read(cx);
            let first = disasm.first_addr().expect("the listing still has rows");
            assert!(
                first < main,
                "paging up must prepend earlier rows: {:016X} vs {:016X}",
                first.0,
                main.0
            );
            assert!(disasm.len() > before_len, "an earlier page was prepended");
            assert_eq!(
                disasm.cursor_addr(),
                Some(main),
                "the cursor stays on the main row it was naming"
            );
        });
    }

    /// With no project open "重新分析" must explain itself instead of starting a job.
    #[gpui_kit::test]
    fn analysis_without_a_project_asks_to_open_one(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        workspace.update(cx, |workspace, cx| workspace.start_analysis(cx));
        assert!(
            !cx.update(|cx| workspace.read(cx).analysis_running()),
            "no worker may start without a project"
        );
        let log = cx.update(|cx| workspace.read(cx).log_rows(Lang::Zh));
        assert!(
            log.iter().any(|(_, line)| line.contains("先打开一个工程")),
            "the log should point at the welcome page: {log:?}"
        );
    }

    /// A real re-analysis runs on its own connection and refreshes the list snapshots.
    #[gpui_kit::test]
    fn reanalysis_refreshes_the_function_list(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/x64/corpus.exe");
        let bytes = std::fs::read(&fixture).expect("fixture binary");
        let project =
            std::env::temp_dir().join(format!("recraft-analysis-{}.rcraft", std::process::id()));
        let _ = std::fs::remove_file(&project);
        recraft_core::Session::create(&project, &bytes, &mut |_, _| {}, &|| false)
            .expect("create project from binary");
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        workspace.update(cx, |workspace, cx| workspace.start_analysis(cx));
        assert!(
            cx.update(|cx| workspace.read(cx).analysis_running()),
            "the job should be running"
        );
        assert!(
            cx.update(|cx| workspace.read(cx).analysis_notice().is_none()),
            "starting a new pass replaces the previous completion notice"
        );
        wait_for_analysis(cx, &workspace);
        assert!(
            cx.update(|cx| workspace.read(cx).functions.len()) > 0,
            "the function list is rebuilt after analysis"
        );
        let function_count = cx.update(|cx| workspace.read(cx).functions.len());
        let notice = cx.update(|cx| workspace.read(cx).analysis_notice().cloned());
        assert!(
            matches!(
                &notice,
                Some(AnalysisNotice::Done { functions: done, .. })
                    if *done == function_count
            ),
            "the finished pass leaves its summary for the status bar: {notice:?}"
        );
        let log = cx.update(|cx| workspace.read(cx).log_rows(Lang::Zh));
        assert!(
            log.iter().any(|(_, line)| line.contains("分析完成")),
            "completion is logged: {log:?}"
        );
        assert!(
            log.iter().any(|(_, line)| line.contains("重新分析…")),
            "the manual command is still logged as a re-run: {log:?}"
        );
        assert!(
            !log.iter().any(|(_, line)| line.contains("自动分析…")),
            "a manual re-run must not be logged as an automatic import pass: {log:?}"
        );
        // corpus.exe has no `main`: the completion jump goes to the loader entry
        // `start`, not to the first row of the newly built function list.
        let (anchor, entry) = cx.update(|cx| {
            let workspace = workspace.read(cx);
            (
                workspace.anchor,
                workspace.session.as_ref().expect("session").entry_point(),
            )
        });
        assert_eq!(anchor, entry, "without main the listing opens at start");
        let other = cx
            .update(|cx| {
                workspace
                    .read(cx)
                    .functions
                    .iter()
                    .find_map(|(addr, _)| (*addr != entry.0).then_some(Address(*addr)))
            })
            .expect("a function away from the entry");
        cx.update(|cx| {
            workspace.update(cx, |workspace, cx| workspace.jump_to(other, cx));
            workspace.update(cx, |workspace, cx| workspace.start_analysis(cx));
        });
        wait_for_analysis(cx, &workspace);
        assert_eq!(
            cx.update(|cx| workspace.read(cx).anchor),
            entry,
            "every completed pass lands on start when there is no main"
        );
        let _ = std::fs::remove_file(&project);
    }

    /// Reopening a project restores the whole derived view: the listing starts at
    /// the saved function, the Functions pane highlights its row, and the
    /// decompiler shows the same function's body.
    #[gpui_kit::test]
    fn opening_restores_the_last_viewed_function_in_all_views(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let project = analyzed_corpus_project("restore");
        let baseline =
            cx.update(|cx| cx.new(|cx| Workspace::open_with_last_function(&project, None, cx)));
        let functions = cx.update(|cx| baseline.read(cx).functions.clone());
        assert!(
            functions.len() >= 2,
            "the fixture needs at least two functions"
        );
        let target = Address(functions[1].0);
        assert_ne!(
            cx.update(|cx| baseline.read(cx).anchor),
            target,
            "the target must differ from the normal landing function"
        );
        baseline.update(cx, |workspace, cx| workspace.jump_to(target, cx));
        let (first_row, target_cursor, title, pseudo) = cx.update(|cx| {
            let workspace = baseline.read(cx);
            (
                workspace.disasm.read(cx).first_addr(),
                workspace.function_cursor,
                workspace.pseudo_title.clone(),
                workspace.pseudo.clone(),
            )
        });

        let restored = cx.update(|cx| {
            cx.new(|cx| Workspace::open_with_last_function(&project, Some(target.0), cx))
        });
        cx.update(|cx| {
            let workspace = restored.read(cx);
            assert_eq!(workspace.anchor, target);
            assert_eq!(
                workspace.function_cursor, target_cursor,
                "the Functions pane highlights the restored function's row"
            );
            assert_eq!(workspace.functions[workspace.function_cursor].0, target.0);
            assert_eq!(
                workspace.disasm.read(cx).first_addr(),
                first_row,
                "the listing starts at the restored function"
            );
            assert_eq!(workspace.pseudo_title, title);
            assert_eq!(
                workspace.pseudo, pseudo,
                "the decompiler shows the restored function's body"
            );
            assert_eq!(
                workspace
                    .project_functions
                    .get(&crate::persist::project_key(&project)),
                Some(&target.0)
            );
        });
        let _ = std::fs::remove_file(&project);
    }

    /// A saved address inside a function resolves to its owning start; an address
    /// from an older analysis that no longer exists falls back to the old landing.
    #[gpui_kit::test]
    fn saved_function_resolves_owner_and_invalid_values_fall_back(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let project = analyzed_corpus_project("resolve");
        let baseline =
            cx.update(|cx| cx.new(|cx| Workspace::open_with_last_function(&project, None, cx)));
        let (fallback, target, inside) = cx.update(|cx| {
            let workspace = baseline.read(cx);
            let functions = workspace
                .session
                .as_ref()
                .expect("session")
                .functions()
                .expect("functions");
            let target = functions[1].start;
            let inside = if target.0 + 1 < functions[1].end.0 {
                target.0 + 1
            } else {
                target.0
            };
            (workspace.anchor, target, inside)
        });

        let owned = cx.update(|cx| {
            cx.new(|cx| Workspace::open_with_last_function(&project, Some(inside), cx))
        });
        assert_eq!(
            cx.update(|cx| owned.read(cx).anchor),
            target,
            "an address inside the saved function opens at that function"
        );

        let stale = cx.update(|cx| {
            cx.new(|cx| Workspace::open_with_last_function(&project, Some(u64::MAX), cx))
        });
        assert_eq!(
            cx.update(|cx| stale.read(cx).anchor),
            fallback,
            "a saved function that no longer exists falls back to the normal landing"
        );
        let _ = std::fs::remove_file(&project);
    }

    /// Clicking another function updates the project's remembered address; moving
    /// onto data does not erase the last real function.
    #[gpui_kit::test]
    fn navigation_remembers_the_owning_function_and_ignores_data(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let project = analyzed_corpus_project("navigate");
        let workspace =
            cx.update(|cx| cx.new(|cx| Workspace::open_with_last_function(&project, None, cx)));
        let key = crate::persist::project_key(&project);
        let (first, target, data) = cx.update(|cx| {
            let workspace = workspace.read(cx);
            let session = workspace.session.as_ref().expect("session");
            let functions = session.functions().expect("functions");
            let data = session
                .strings()
                .unwrap_or_default()
                .into_iter()
                .map(|entry| entry.addr.0)
                .find(|addr| {
                    functions
                        .iter()
                        .all(|function| *addr < function.start.0 || *addr >= function.end.0)
                })
                .unwrap_or(u64::MAX);
            (
                workspace.anchor,
                Address(functions[1].start.0),
                Address(data),
            )
        });
        assert_eq!(
            cx.update(|cx| workspace.read(cx).project_functions.get(&key).copied()),
            Some(first.0),
            "the initial landing function is recorded for the project"
        );
        workspace.update(cx, |workspace, cx| workspace.jump_to(target, cx));
        cx.update(|cx| {
            let workspace = workspace.read(cx);
            assert_eq!(
                workspace.project_functions.get(&key).copied(),
                Some(target.0)
            );
            assert!(workspace.view_dirty);
        });

        workspace.update(cx, |workspace, _| workspace.view_dirty = false);
        workspace.update(cx, |workspace, cx| workspace.jump_to(data, cx));
        cx.update(|cx| {
            let workspace = workspace.read(cx);
            assert_eq!(
                workspace.project_functions.get(&key).copied(),
                Some(target.0),
                "data rows keep the project's last real function"
            );
            assert!(!workspace.view_dirty);
        });
        let _ = std::fs::remove_file(&project);
    }

    /// A program whose CRT startup analysis recognises `main` lands there as soon as
    /// the pass completes, even though the freshly imported project opened at `start`.
    #[gpui_kit::test]
    fn analysis_lands_on_main_when_the_program_has_one(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/real/crackme/crackme.exe");
        if !fixture.exists() {
            eprintln!(
                "skipping: {} is missing; run corpus/real/crackme/build.ps1",
                fixture.display()
            );
            return;
        }
        let bytes = std::fs::read(&fixture).expect("crackme fixture binary");
        let project = std::env::temp_dir().join(format!(
            "recraft-analysis-main-{}.rcraft",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&project);
        recraft_core::Session::create(&project, &bytes, &mut |_, _| {}, &|| false)
            .expect("create project from binary");
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        let entry = cx.update(|cx| {
            let workspace = workspace.read(cx);
            assert_eq!(
                workspace.anchor,
                workspace.session.as_ref().expect("session").entry_point(),
                "the raw import starts at the loader entry before analysis"
            );
            workspace.session.as_ref().expect("session").entry_point()
        });
        workspace.update(cx, |workspace, cx| workspace.start_analysis(cx));
        wait_for_analysis(cx, &workspace);
        let (anchor, main, cursor) = cx.update(|cx| {
            let workspace = workspace.read(cx);
            let main = workspace
                .functions
                .iter()
                .enumerate()
                .find_map(|(index, (addr, row))| {
                    let name = row.split_whitespace().next();
                    (name == Some("main")).then_some((Address(*addr), index))
                });
            (workspace.anchor, main, workspace.function_cursor)
        });
        let (main, main_index) = main.expect("the startup signature names main");
        assert_ne!(main, entry);
        assert_eq!(anchor, main, "analysis completion jumps to main");
        assert_eq!(
            cursor, main_index,
            "the Functions pane highlights the same main row the listing landed on"
        );
        // The visible index follows the quick filter, and clearing the filter must
        // restore the highlight to main's unfiltered row.
        workspace.update(cx, |workspace, _| {
            workspace.set_filter("pane_functions", "main ".to_owned());
        });
        assert_eq!(
            cx.update(|cx| workspace.read(cx).function_cursor),
            0,
            "the filtered list highlights main at its visible index"
        );
        workspace.update(cx, |workspace, _| {
            workspace.set_filter("pane_functions", String::new());
        });
        assert_eq!(
            cx.update(|cx| workspace.read(cx).function_cursor),
            main_index,
            "clearing the filter restores main's original row"
        );
        let _ = std::fs::remove_file(&project);
    }

    /// `/` on the decompile pane writes the pseudo comment slot; the refreshed
    /// pane must actually show it, and undo/redo must add and remove the row.
    #[gpui_kit::test]
    fn decompile_comment_written_from_the_pane_shows_and_undo_removes_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/x64/corpus.exe");
        let bytes =
            std::fs::read(&fixture).expect("corpus.exe fixture (run corpus/build.ps1 first)");
        let project = std::env::temp_dir().join(format!(
            "recraft-pseudo-comments-{}.rcraft",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&project);
        let mut session = Session::create(&project, &bytes, &mut |_, _| {}, &|| false)
            .expect("create project from binary");
        let result = recraft_analysis::analyze(&mut session).expect("analyze corpus fixture");
        recraft_analysis::persist(&mut session, &result).expect("persist analysis");
        drop(session);
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        let addr = cx.update(|cx| {
            workspace
                .read(cx)
                .pseudo
                .first()
                .map(|(addr, _)| Address(*addr))
                .expect("the fixture has a decompiled function")
        });
        let note = "note from the pane";
        workspace.update(cx, |workspace, cx| {
            workspace.pseudo_view.update(cx, |view, _| {
                view.push_for_test(crate::pseudo::Command::Trailing(addr, note.to_owned()));
            });
            workspace.handle_commands(cx);
        });
        let texts = cx.update(|cx| {
            workspace
                .read(cx)
                .pseudo_view
                .read_with(cx, |view, _| view.display_texts_for_test())
        });
        assert!(
            texts
                .iter()
                .any(|text| text.ends_with(&format!("  // {note}"))),
            "the comment is appended to the row it annotates: {texts:?}"
        );
        let stored = cx.update(|cx| {
            let workspace = workspace.read(cx);
            let session = workspace.session.as_ref().expect("open session");
            (
                session
                    .comment_at(addr, recraft_core::CommentKind::Pseudo)
                    .expect("read pseudo slot"),
                session
                    .comment_at(addr, recraft_core::CommentKind::Regular)
                    .expect("read regular slot"),
            )
        });
        assert_eq!(stored.0.as_deref(), Some(note));
        assert_eq!(
            stored.1, None,
            "the decompile pane must not touch the disassembly comment"
        );

        workspace.update(cx, |workspace, cx| workspace.undo(cx));
        let texts = cx.update(|cx| {
            workspace
                .read(cx)
                .pseudo_view
                .read_with(cx, |view, _| view.display_texts_for_test())
        });
        assert!(
            !texts.iter().any(|text| text.contains(note)),
            "undo removes the displayed comment: {texts:?}"
        );
        workspace.update(cx, |workspace, cx| workspace.redo(cx));
        let texts = cx.update(|cx| {
            workspace
                .read(cx)
                .pseudo_view
                .read_with(cx, |view, _| view.display_texts_for_test())
        });
        assert!(
            texts
                .iter()
                .any(|text| text.ends_with(&format!("  // {note}"))),
            "redo brings the comment back after reload: {texts:?}"
        );

        // Revisiting the function uses the cached decompiler output, but the
        // comment is user data and must always be read fresh from the session.
        workspace.update(cx, |workspace, cx| workspace.jump_to(addr, cx));
        let updated = "after cache";
        workspace.update(cx, |workspace, _cx| {
            workspace
                .session
                .as_mut()
                .expect("open session")
                .execute(recraft_core::Command::SetComment {
                    addr,
                    kind: recraft_core::CommentKind::Pseudo,
                    text: Some(updated.to_owned()),
                })
                .expect("update the stored comment");
        });
        workspace.update(cx, |workspace, cx| workspace.jump_to(addr, cx));
        let texts = cx.update(|cx| {
            workspace
                .read(cx)
                .pseudo_view
                .read_with(cx, |view, _| view.display_texts_for_test())
        });
        assert!(
            texts
                .iter()
                .any(|text| text.ends_with(&format!("  // {updated}"))),
            "a cached revisit shows the latest comment, not the cached text: {texts:?}"
        );
        let _ = std::fs::remove_file(&project);
    }

    /// Editing a literal goes through `SetString`; undo restores it (local project only).
    #[gpui_kit::test]
    #[ignore = "needs .tmp/w3-notepad.rcraft next to the crate"]
    fn editing_a_string_writes_it_back(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let Some(path) = copy_notepad_fixture() else {
            return;
        };
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&path, cx)));
        let (addr, before) = cx.update(|cx| {
            let workspace = workspace.read(cx);
            let row = workspace
                .strings_rows
                .first()
                .expect("the project has strings");
            (row.addr, row.text.clone())
        });
        workspace.update(cx, |workspace, cx| {
            workspace.open_string_edit(addr, "recraft_probe".to_owned(), cx);
            workspace.commit_string_edit(cx);
        });
        let edited = cx.update(|cx| {
            workspace
                .read(cx)
                .strings_rows
                .iter()
                .find(|row| row.addr == addr)
                .map(|row| row.text.clone())
        });
        assert_eq!(
            edited.as_deref(),
            Some("recraft_probe"),
            "the row re-reads the edit"
        );
        workspace.update(cx, |workspace, cx| workspace.undo(cx));
        let restored = cx.update(|cx| {
            workspace
                .read(cx)
                .strings_rows
                .iter()
                .find(|row| row.addr == addr)
                .map(|row| row.text.clone())
        });
        assert_eq!(restored, Some(before), "undo restores the original text");
        let _ = std::fs::remove_file(&path);
    }

    /// Hiding removes the row from the list; undo brings it back (local project only).
    #[gpui_kit::test]
    #[ignore = "needs .tmp/w3-notepad.rcraft next to the crate"]
    fn hiding_a_string_removes_the_row_and_undo_brings_it_back(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let Some(path) = copy_notepad_fixture() else {
            return;
        };
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&path, cx)));
        let (addr, before) = cx.update(|cx| {
            let row = &workspace.read(cx).strings_rows[0];
            (row.addr, row.text.clone())
        });
        workspace.update(cx, |workspace, cx| {
            workspace.set_string_hidden(addr, true, cx)
        });
        let hidden = cx.update(|cx| {
            workspace
                .read(cx)
                .strings_rows
                .iter()
                .any(|row| row.addr == addr)
        });
        assert!(!hidden, "a hidden string leaves the list");
        workspace.update(cx, |workspace, cx| workspace.undo(cx));
        let restored = cx.update(|cx| {
            workspace
                .read(cx)
                .strings_rows
                .iter()
                .find(|row| row.addr == addr)
                .map(|row| row.text.clone())
        });
        assert_eq!(restored, Some(before), "undo restores the hidden row");
        let _ = std::fs::remove_file(&path);
    }

    /// `A` on a hidden string un-hides the item and keeps its decoded text.
    #[gpui_kit::test]
    #[ignore = "needs .tmp/w3-notepad.rcraft next to the crate"]
    fn marking_a_hidden_string_restores_the_row(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let Some(project) = copy_notepad_fixture() else {
            return;
        };
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        let (addr, text) = cx.update(|cx| {
            let row = &workspace.read(cx).strings_rows[0];
            (row.addr, row.text.clone())
        });
        workspace.update(cx, |workspace, cx| {
            workspace.set_string_hidden(addr, true, cx)
        });
        assert!(
            !cx.update(|cx| {
                workspace
                    .read(cx)
                    .strings_rows
                    .iter()
                    .any(|row| row.addr == addr)
            }),
            "the row is hidden first"
        );
        workspace.update(cx, |workspace, cx| {
            workspace.mark_as_string(Address(addr), None, cx)
        });
        let row = cx.update(|cx| {
            workspace
                .read(cx)
                .strings_rows
                .iter()
                .find(|row| row.addr == addr)
                .map(|row| (row.text.clone(), row.overridden))
        });
        assert_eq!(row, Some((text, false)), "A restores the hidden string");
        let _ = std::fs::remove_file(&project);
    }

    /// With no project, "标为字符串" explains itself instead of touching a session.
    #[gpui_kit::test]
    fn marking_a_string_without_a_project_asks_to_open_one(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        workspace.update(cx, |workspace, cx| {
            workspace.mark_as_string(Address::new(0x1000), None, cx)
        });
        let log = cx.update(|cx| workspace.read(cx).log_rows(Lang::Zh));
        assert!(
            log.iter().any(|(_, line)| line.contains("先打开一个工程")),
            "the log should point at the welcome page: {log:?}"
        );
    }

    /// `N`'s command resolves a displayed local name to its generated identifier,
    /// writes through the core command bus, and undo restores the listing.
    #[gpui_kit::test]
    fn decompile_rename_command_renames_recovered_locals_and_undoes(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        fn is_token(text: &str, token: &str) -> bool {
            text.split(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
                .any(|part| part == token)
        }
        fn declared_generated_local(rows: &[(u64, String)]) -> Option<String> {
            rows.iter().find_map(|(_, line)| {
                let code = line.split("//").next()?.trim();
                if !code.ends_with(';') || code.contains('=') || code.contains('(') {
                    return None;
                }
                let declarator = code.trim_end_matches(';').split('[').next()?.trim();
                let name = declarator.split_whitespace().last()?;
                let digits = name.strip_prefix('v')?;
                (!digits.is_empty() && digits.chars().all(|ch| ch.is_ascii_digit()))
                    .then(|| name.to_owned())
            })
        }

        let project = analyzed_corpus_project("decompile-rename");
        let (func, original) = {
            let mut session = Session::open(&project).expect("open corpus project");
            let functions = session.functions().expect("functions");
            let found = functions.into_iter().find_map(|function| {
                let rows = pseudo_for(&mut session, function.start, Lang::Zh).rows;
                declared_generated_local(&rows).map(|name| (function.start, name))
            });
            let Some(found) = found else {
                let _ = std::fs::remove_file(&project);
                return;
            };
            found
        };
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        workspace.update(cx, |workspace, cx| workspace.jump_to(func, cx));
        let texts = |cx: &mut TestAppContext| -> Vec<String> {
            cx.update(|cx| {
                workspace
                    .read(cx)
                    .pseudo_view
                    .read_with(cx, |view, _| view.display_texts_for_test())
            })
        };
        assert!(
            texts(cx).iter().any(|line| is_token(line, &original)),
            "the generated local is displayed before the rename"
        );

        workspace.update(cx, |workspace, cx| {
            workspace.pseudo_view.update(cx, |view, _| {
                view.push_for_test(crate::pseudo::Command::RenameVariable {
                    addr: func,
                    from: original.clone(),
                    to: "total_count".to_owned(),
                });
            });
            workspace.handle_commands(cx);
        });
        let renamed = texts(cx);
        assert!(
            renamed.iter().any(|line| is_token(line, "total_count")),
            "the alias is rendered after the edit: {renamed:?}"
        );
        assert!(
            !renamed.iter().any(|line| is_token(line, &original)),
            "the generated local is replaced everywhere: {renamed:?}"
        );

        // Renaming the displayed alias again must update the same underlying alias.
        workspace.update(cx, |workspace, cx| {
            workspace.pseudo_view.update(cx, |view, _| {
                view.push_for_test(crate::pseudo::Command::RenameVariable {
                    addr: func,
                    from: "total_count".to_owned(),
                    to: "running_total".to_owned(),
                });
            });
            workspace.handle_commands(cx);
        });
        let twice = texts(cx);
        assert!(
            twice.iter().any(|line| is_token(line, "running_total")),
            "{twice:?}"
        );
        assert!(
            !twice.iter().any(|line| is_token(line, "total_count")),
            "{twice:?}"
        );

        workspace.update(cx, |workspace, cx| workspace.undo(cx));
        workspace.update(cx, |workspace, cx| workspace.undo(cx));
        let restored = texts(cx);
        assert!(
            restored.iter().any(|line| is_token(line, &original)),
            "undo restores the generated local: {restored:?}"
        );

        // Unicode names entered through the IME flow through the same command bus
        // and can be renamed again using the displayed Chinese alias.
        workspace.update(cx, |workspace, cx| {
            workspace.pseudo_view.update(cx, |view, _| {
                view.push_for_test(crate::pseudo::Command::RenameVariable {
                    addr: func,
                    from: original.clone(),
                    to: "计数值".to_owned(),
                });
            });
            workspace.handle_commands(cx);
        });
        let chinese = texts(cx);
        assert!(
            chinese.iter().any(|line| is_token(line, "计数值")),
            "the Chinese alias is rendered: {chinese:?}"
        );
        assert!(
            !chinese.iter().any(|line| is_token(line, &original)),
            "the generated local is replaced by the Chinese alias: {chinese:?}"
        );
        workspace.update(cx, |workspace, cx| {
            workspace.pseudo_view.update(cx, |view, _| {
                view.push_for_test(crate::pseudo::Command::RenameVariable {
                    addr: func,
                    from: "计数值".to_owned(),
                    to: "总数2".to_owned(),
                });
            });
            workspace.handle_commands(cx);
        });
        let chinese_twice = texts(cx);
        assert!(
            chinese_twice.iter().any(|line| is_token(line, "总数2")),
            "{chinese_twice:?}"
        );
        assert!(
            !chinese_twice.iter().any(|line| is_token(line, "计数值")),
            "{chinese_twice:?}"
        );
        workspace.update(cx, |workspace, cx| workspace.undo(cx));
        workspace.update(cx, |workspace, cx| workspace.undo(cx));
        assert!(
            texts(cx).iter().any(|line| is_token(line, &original)),
            "undo restores the generated local after Chinese renames"
        );

        // A stack-slot token uses the same `N` command but is resolved to the
        // existing `RenameVar` bus command instead of a local alias.
        let stack_slot = restored.iter().find_map(|line| {
            line.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                .find(|token| {
                    token.strip_prefix("var_").is_some_and(|hex| {
                        !hex.is_empty() && hex.chars().all(|ch| ch.is_ascii_hexdigit())
                    })
                })
                .map(str::to_owned)
        });
        if let Some(slot) = stack_slot {
            workspace.update(cx, |workspace, cx| {
                workspace.pseudo_view.update(cx, |view, _| {
                    view.push_for_test(crate::pseudo::Command::RenameVariable {
                        addr: func,
                        from: slot.clone(),
                        to: "stack_buffer".to_owned(),
                    });
                });
                workspace.handle_commands(cx);
            });
            let renamed_stack = texts(cx);
            assert!(
                renamed_stack
                    .iter()
                    .any(|line| is_token(line, "stack_buffer")),
                "{renamed_stack:?}"
            );
            assert!(
                !renamed_stack.iter().any(|line| is_token(line, &slot)),
                "{renamed_stack:?}"
            );
            workspace.update(cx, |workspace, cx| workspace.undo(cx));
            assert!(
                texts(cx).iter().any(|line| is_token(line, &slot)),
                "undo restores the stack slot"
            );
        }
        let _ = std::fs::remove_file(&project);
    }

    #[test]
    fn stack_slot_tokens_use_the_printer_spelling() {
        assert_eq!(parse_var_slot_token("var_30"), Some(0x30));
        assert_eq!(parse_var_slot_token("var_n8"), Some(-8));
        assert_eq!(parse_var_slot_token("var_n10"), Some(-0x10));
        assert_eq!(parse_var_slot_token("var_"), None);
        assert_eq!(parse_var_slot_token("var_xyz"), None);
        assert_eq!(parse_var_slot_token("count"), None);
    }

    /// The decompiler's literal table is what makes `X` on a string work: the row
    /// renders the quoted text, and the table says which data address it names.
    /// Uses the local notepad fixture, so CI (without it) simply returns.
    #[test]
    fn decompiled_string_rows_carry_the_literal_data_address() {
        let path = std::path::Path::new("../../.tmp/notepad.rcraft");
        if !path.exists() {
            return;
        }
        let mut session = Session::open(path).expect("open project");
        let start = Address::new(0x140002800);
        let body = pseudo_for(&mut session, start, Lang::Zh);
        let (rows, literals) = (body.rows, body.literals);
        let (row_addr, row_text) = rows
            .iter()
            .find(|(_, text)| text.contains("Unknown exception"))
            .expect("the string row is in the body");
        let literal = crate::pseudo::first_string_literal(row_text).expect("quoted literal");
        let quoted = format!("\"{literal}\"");
        let data = literals
            .iter()
            .find(|(known, _)| *known == quoted)
            .map(|(_, addr)| *addr)
            .unwrap_or_else(|| panic!("no data address for {quoted:?} in {literals:?}"));
        // The string's reference really is inside this statement. The row address
        // is the statement's address, which can sit after the `lea` that loads the
        // literal (0x140002811 here vs 0x140002805), so the lookup deliberately
        // matches the quoted text instead of asking for xrefs at the row address.
        let xrefs = session.xrefs_to(data).expect("xrefs");
        assert!(
            xrefs.iter().any(|xref| xref.from.0 <= *row_addr),
            "the literal's data should be referenced by the row's statement: {xrefs:?}"
        );
    }

    /// `X` raised from the decompile pane must reach the workspace and open the
    /// xref window over the decompile view itself — not switch to the listing.
    #[gpui_kit::test]
    fn a_decompile_xref_command_fills_the_xref_window(cx: &mut TestAppContext) {
        let path = std::path::Path::new("../../.tmp/notepad.rcraft");
        if !path.exists() {
            return;
        }
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(path, cx)));
        let data = Address::new(0x14002a7c0);
        let (count, title, focus, pseudo_has_xrefs, disasm_has_xrefs) = cx.update(|cx| {
            workspace.update(cx, |workspace, cx| {
                // Precondition: a listing-origin overlay is open. The decompile
                // `X` replaces it instead of stacking a second stale window.
                workspace.show_xrefs(
                    XrefRequest {
                        addr: data,
                        incoming: true,
                        origin: XrefOrigin::Listing,
                        anchor: None,
                        name: None,
                        local: None,
                    },
                    cx,
                );
                assert!(workspace.disasm.read(cx).has_xrefs());
                workspace.pseudo_view.update(cx, |view, _| {
                    view.push_for_test(crate::pseudo::Command::XrefsTo {
                        target: crate::pseudo::XrefTarget::Literal(data),
                        anchor: data,
                    });
                });
                workspace.handle_commands(cx);
                (
                    workspace.xrefs.len(),
                    workspace.xrefs_title.clone(),
                    workspace.focus_request,
                    workspace.pseudo_view.read(cx).has_xrefs(),
                    workspace.disasm.read(cx).has_xrefs(),
                )
            })
        });
        assert_eq!(count, 1, "the string is referenced once in notepad");
        assert!(title.contains("14002A7C0"), "title names the data: {title}");
        assert_eq!(
            focus,
            Some(crate::panes::Pane::Pseudo),
            "X stays on the decompile tab"
        );
        assert!(
            pseudo_has_xrefs,
            "the xref overlay belongs to the decompile view"
        );
        assert!(!disasm_has_xrefs, "the listing does not steal the overlay");
    }

    /// `X` on a local variable lists the decompiled function's own uses with
    /// IDA's use letters; following such a row returns to the decompile pane on
    /// exactly that line, even when its address is shared with the signature.
    #[gpui_kit::test]
    fn local_xrefs_list_code_uses_and_follow_back_to_the_decompiler(cx: &mut TestAppContext) {
        let path = std::path::Path::new("../../.tmp/notepad.rcraft");
        if !path.exists() {
            return;
        }
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(path, cx)));
        let (lines, rows, title, focus_after_x) = cx.update(|cx| {
            workspace.update(cx, |ws, cx| {
                ws.jump_to(Address(0x140001008), cx);
                let anchor = ws
                    .pseudo
                    .iter()
                    .find(|(_, text)| text.contains("&var_30"))
                    .map(|(addr, _)| Address(*addr))
                    .expect("v5 = &var_30 row");
                ws.open_pseudo_xrefs(
                    crate::pseudo::XrefTarget::Local("var_30".to_owned()),
                    anchor,
                    cx,
                );
                let lines: Vec<String> = ws.xrefs.iter().map(|(_, line)| line.clone()).collect();
                let rows = ws
                    .pseudo_view
                    .read(cx)
                    .xref_rows_for_test()
                    .expect("the xref window is open")
                    .to_vec();
                (lines, rows, ws.xrefs_title.clone(), ws.focus_request)
            })
        });
        assert_eq!(
            focus_after_x,
            Some(crate::panes::Pane::Pseudo),
            "the xref overlay stays on the decompile view"
        );
        assert!(title.contains("var_30"), "title names the local: {title:?}");
        assert_eq!(rows.len(), 2, "declaration + address-taken use: {rows:?}");
        let decl = rows
            .iter()
            .find(|row| row.text.contains("var_30[0x28]"))
            .expect("declaration row");
        let offset = rows
            .iter()
            .find(|row| row.text.contains("&var_30"))
            .expect("offset row");
        assert_eq!((decl.kind, decl.kind_name), ('w', "define"));
        assert_eq!((offset.kind, offset.kind_name), ('o', "offset"));
        assert!(offset.current, "the statement X was asked from is current");
        assert!(decl.pseudo_row.is_some(), "local rows carry the exact line");
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with('▶') && line.contains("&var_30")),
            "the offset use is marked current: {lines:?}"
        );

        let (focus_after_follow, cursor) = cx.update(|cx| {
            workspace.update(cx, |ws, cx| {
                ws.pseudo_view.update(cx, |view, _| {
                    view.push_for_test(crate::pseudo::Command::FollowXrefRow {
                        addr: Address(decl.addr),
                        row: decl.pseudo_row.expect("local row"),
                    });
                });
                ws.handle_commands(cx);
                (ws.focus_request, ws.pseudo_view.read(cx).cursor_row())
            })
        });
        assert_eq!(
            focus_after_follow,
            Some(crate::panes::Pane::Pseudo),
            "following a decompile-origin xref returns to the pseudocode"
        );
        let (addr, text) = cursor.expect("pseudo cursor row");
        assert_eq!(addr, Address(decl.addr));
        assert!(
            text.contains("var_30[0x28]"),
            "the exact declaration row is selected, not the signature at the same address: {text:?}"
        );
    }

    /// Following a code reference from another function switches the decompile
    /// view to that function and selects the statement covering the call site;
    /// a data target has no pseudo-C row and falls back to the listing.
    #[gpui_kit::test]
    fn following_a_decompile_xref_into_another_function_stays_in_the_decompiler(
        cx: &mut TestAppContext,
    ) {
        let path = std::path::Path::new("../../.tmp/notepad.rcraft");
        if !path.exists() {
            return;
        }
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(path, cx)));
        let (site, focus_after_x) = cx.update(|cx| {
            workspace.update(cx, |ws, cx| {
                ws.jump_to(Address(0x140001008), cx);
                let anchor = ws
                    .pseudo
                    .iter()
                    .find(|(_, text)| text.contains("sub_1400012dc"))
                    .map(|(addr, _)| Address(*addr))
                    .expect("call row");
                ws.open_pseudo_xrefs(
                    crate::pseudo::XrefTarget::Symbol {
                        name: "sub_1400012dc".to_owned(),
                        addr: Address(0x1400012dc),
                    },
                    anchor,
                    cx,
                );
                let rows = ws
                    .pseudo_view
                    .read(cx)
                    .xref_rows_for_test()
                    .expect("the xref window is open");
                let site = rows
                    .iter()
                    .map(|row| row.addr)
                    .find(|addr| *addr >= 0x140001094 && *addr < 0x1400011b4)
                    .expect("a call site in another function");
                (site, ws.focus_request)
            })
        });
        assert_eq!(
            focus_after_x,
            Some(crate::panes::Pane::Pseudo),
            "X from the decompiler keeps the decompile tab in front"
        );
        let (focus, title, cursor, expected) = cx.update(|cx| {
            workspace.update(cx, |ws, cx| {
                ws.pseudo_view.update(cx, |view, _| {
                    view.push_for_test(crate::pseudo::Command::XrefFollow(Address(site)));
                });
                ws.handle_commands(cx);
                let expected = ws
                    .pseudo
                    .iter()
                    .map(|(addr, _)| *addr)
                    .rposition(|addr| addr <= site)
                    .map(|index| ws.pseudo[index].0);
                (
                    ws.focus_request,
                    ws.pseudo_title.clone(),
                    ws.pseudo_view.read(cx).cursor_row(),
                    expected,
                )
            })
        });
        assert_eq!(focus, Some(crate::panes::Pane::Pseudo));
        assert_eq!(
            title, "sub_140001094",
            "the owning function's body is shown"
        );
        let (addr, _) = cursor.expect("pseudo cursor row");
        assert_eq!(
            Some(addr.0),
            expected,
            "the cursor lands on the statement covering the call site {site:016X}"
        );

        let data = Address(0x14002a7c0);
        let (focus, anchor) = cx.update(|cx| {
            workspace.update(cx, |ws, cx| {
                ws.open_pseudo_xrefs(crate::pseudo::XrefTarget::Literal(data), Address(site), cx);
                ws.pseudo_view.update(cx, |view, _| {
                    view.push_for_test(crate::pseudo::Command::XrefFollow(data));
                });
                ws.handle_commands(cx);
                (ws.focus_request, ws.anchor)
            })
        });
        assert_eq!(
            focus,
            Some(crate::panes::Pane::View),
            "data has no pseudo-C row, so the listing shows it"
        );
        assert_eq!(anchor, data);
    }

    /// An identifier neither the pane nor the project's name table knows gets
    /// a status-line message, not an empty xref window.
    #[gpui_kit::test]
    fn x_on_an_unknown_identifier_reports_it_instead_of_opening_an_empty_window(
        cx: &mut TestAppContext,
    ) {
        let path = std::path::Path::new("../../.tmp/notepad.rcraft");
        if !path.exists() {
            return;
        }
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(path, cx)));
        let (status, has_xrefs, focus) = cx.update(|cx| {
            workspace.update(cx, |ws, cx| {
                ws.jump_to(Address(0x140001008), cx);
                let anchor = Address(0x140001008);
                ws.open_pseudo_xrefs(
                    crate::pseudo::XrefTarget::Unknown("field_8".to_owned()),
                    anchor,
                    cx,
                );
                (
                    ws.status.clone(),
                    ws.disasm.read(cx).has_xrefs() || ws.pseudo_view.read(cx).has_xrefs(),
                    ws.focus_request,
                )
            })
        });
        assert!(
            status.contains("field_8"),
            "the status line names the unresolved symbol: {status:?}"
        );
        assert!(!has_xrefs, "no empty cross-reference window is opened");
        assert_eq!(focus, None, "the listing overlay is not raised");
    }

    /// End-to-end undo against a local project; ignored because CI has no fixture.
    #[test]
    #[ignore = "needs .tmp/w3-notepad.rcraft next to the crate"]
    fn undo_restores_a_rename_on_a_real_project() {
        let path = std::path::Path::new("../../.tmp/w3-notepad.rcraft");
        if !path.exists() {
            return;
        }
        let mut session = Session::open(path).expect("open project");
        let func = session.functions().expect("functions")[0].start;
        let before = session
            .functions_named()
            .expect("named")
            .into_iter()
            .find(|(function, _)| function.start.0 == func.0)
            .and_then(|(_, name)| name);
        session
            .execute(recraft_core::Command::Rename {
                addr: func,
                name: Some("zz_undo_probe".to_owned()),
            })
            .expect("rename");
        let renamed = session
            .names()
            .expect("names")
            .into_iter()
            .find(|(addr, _)| addr.0 == func.0)
            .map(|(_, name)| name);
        assert_eq!(renamed.as_deref(), Some("zz_undo_probe"));
        session.undo().expect("undo");
        let restored = session
            .names()
            .expect("names")
            .into_iter()
            .find(|(addr, _)| addr.0 == func.0)
            .map(|(_, name)| name);
        assert_eq!(restored, before);
    }
    #[gpui_kit::test]
    fn struct_rows_flatten_structs_and_fields(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        cx.update(|cx| {
            workspace.update(cx, |workspace, _| {
                workspace.structs = std::sync::Arc::new(vec![recraft_core::StructDef {
                    name: "Probe".to_owned(),
                    size: 16,
                    fields: vec![
                        recraft_core::StructField {
                            offset: 0,
                            name: "id".to_owned(),
                            kind: "u32".to_owned(),
                        },
                        recraft_core::StructField {
                            offset: 8,
                            name: "next".to_owned(),
                            kind: "ptr".to_owned(),
                        },
                    ],
                }]);
                let rows = workspace.struct_rows();
                assert_eq!(rows.len(), 3);
                assert!(rows[0].1.contains("Probe"));
                assert!(
                    rows[1].1.contains("+0x0")
                        && rows[1].1.contains("u32")
                        && rows[1].1.contains("id")
                );
                assert!(rows[2].1.contains("+0x8") && rows[2].1.contains("ptr"));
            });
        });
    }
    #[test]
    fn struct_draft_validates_and_builds_fields() {
        let mut draft = StructDraft::with_defaults();
        draft.name = "Probe".to_owned();
        draft.size = "16".to_owned();
        assert!(
            draft.build(Lang::Zh).is_ok(),
            "a named struct with a size should build"
        );
        // A nameless struct is rejected with a message rather than panicking.
        let mut nameless = draft.clone();
        nameless.name = "   ".to_owned();
        assert!(nameless.build(Lang::Zh).is_err());
        // Fields are parsed from the pending row and cleared afterwards.
        draft.field_offset = "8".to_owned();
        draft.field_kind = "ptr".to_owned();
        draft.field_name = "next".to_owned();
        draft.push_field(Lang::Zh).expect("field pushes");
        assert_eq!(draft.fields.len(), 1);
        assert_eq!(draft.fields[0].offset, 8);
        assert_eq!(draft.fields[0].name, "next");
        assert!(
            draft.field_name.is_empty(),
            "the row is cleared after adding"
        );
        let def = draft.build(Lang::Zh).expect("build with a field");
        assert_eq!(def.fields.len(), 1);
        // Typing goes into the focused slot.
        draft.focus = 2;
        edit_struct_field(&mut draft, Some("4"), false);
        assert_eq!(draft.field_offset, "4");
        edit_struct_field(&mut draft, None, true);
        assert_eq!(draft.field_offset, "");
    }
    #[test]
    fn ai_prompt_prefixes_the_attached_selection() {
        assert_eq!(
            ai_prompt("为什么", Some("00000001  mov rax, 1"), true, Lang::Zh),
            "选中内容：00000001  mov rax, 1\n\n为什么"
        );
        // The switch off, or no selection, sends the question alone.
        assert_eq!(ai_prompt("为什么", Some("x"), false, Lang::Zh), "为什么");
        assert_eq!(ai_prompt("为什么", None, true, Lang::Zh), "为什么");
        assert_eq!(ai_prompt("为什么", Some(""), true, Lang::Zh), "为什么");
    }

    fn ai_roles_and_texts(messages: &[AiMessage]) -> Vec<(AiRole, &str)> {
        messages
            .iter()
            .map(|message| (message.role, message.text.as_str()))
            .collect()
    }

    /// The reported bug: a plain answer streams as deltas, then the agent sends the full
    /// text again as `Answer`. The transcript must end with one AI bubble, holding the
    /// final snapshot rather than the accumulated deltas or a second copy.
    #[test]
    fn ai_streamed_answer_is_shown_once() {
        let mut messages = vec![AiMessage {
            role: AiRole::User,
            text: "你好".to_owned(),
            open: false,
        }];
        let mut streaming = false;
        let mut finished = false;
        for event in [
            AiEvent::TurnStart,
            AiEvent::Delta("你好！".to_owned()),
            AiEvent::Delta("我是 ReCraft".to_owned()),
            AiEvent::Answer("你好！我是 ReCraft。".to_owned()),
        ] {
            finished = apply_ai_event(&mut messages, &mut streaming, event);
        }
        assert!(finished);
        assert!(!streaming);
        assert_eq!(
            ai_roles_and_texts(&messages),
            vec![
                (AiRole::User, "你好"),
                (AiRole::Assistant, "你好！我是 ReCraft。"),
            ]
        );
    }

    /// An answer that arrives without any streamed deltas still gets exactly one bubble.
    #[test]
    fn ai_answer_without_deltas_is_shown_once() {
        let mut messages = vec![AiMessage {
            role: AiRole::User,
            text: "你好".to_owned(),
            open: false,
        }];
        let mut streaming = false;
        let finished = apply_ai_event(
            &mut messages,
            &mut streaming,
            AiEvent::Answer("直接回答".to_owned()),
        );
        assert!(finished);
        assert_eq!(
            ai_roles_and_texts(&messages),
            vec![(AiRole::User, "你好"), (AiRole::Assistant, "直接回答")]
        );
    }

    /// Thinking deltas collect into a collapsible block that is open while the
    /// model reasons and folds as soon as the answer (or a tool round) begins.
    #[test]
    fn ai_reasoning_streams_into_a_thinking_block_and_folds() {
        let mut messages = vec![AiMessage {
            role: AiRole::User,
            text: "why?".to_owned(),
            open: false,
        }];
        let mut streaming = false;
        for event in [
            AiEvent::TurnStart,
            AiEvent::Reasoning("check ".to_owned()),
            AiEvent::Reasoning("imports".to_owned()),
        ] {
            assert!(!apply_ai_event(&mut messages, &mut streaming, event));
        }
        assert_eq!(
            ai_roles_and_texts(&messages),
            vec![(AiRole::User, "why?"), (AiRole::Thinking, "check imports")]
        );
        assert!(messages[1].open, "thinking stays expanded while it streams");
        assert_eq!(messages[1].role, AiRole::Thinking);

        for event in [
            AiEvent::Tool("list_imports {}".to_owned()),
            AiEvent::TurnStart,
            AiEvent::Reasoning("more".to_owned()),
            AiEvent::Delta("final".to_owned()),
            AiEvent::Answer("final".to_owned()),
        ] {
            apply_ai_event(&mut messages, &mut streaming, event);
        }
        assert_eq!(
            ai_roles_and_texts(&messages),
            vec![
                (AiRole::User, "why?"),
                (AiRole::Thinking, "check imports"),
                (AiRole::Tool, "list_imports {}"),
                (AiRole::Thinking, "more"),
                (AiRole::Assistant, "final"),
            ]
        );
        assert!(
            messages
                .iter()
                .filter(|message| message.role == AiRole::Thinking)
                .all(|message| !message.open),
            "finished thinking blocks fold once the answer or tool row arrives"
        );
    }

    /// Narration streamed before tool calls is not part of the answer: `Retract` drops
    /// it, the tool line stays, and the next round streams into a fresh bubble.
    #[test]
    fn ai_narration_before_tools_is_retracted() {
        let mut messages = vec![AiMessage {
            role: AiRole::User,
            text: "哪些函数调用了 CreateFileW".to_owned(),
            open: false,
        }];
        let mut streaming = false;
        let mut finished = false;
        for event in [
            AiEvent::TurnStart,
            AiEvent::Delta("我先查一下。".to_owned()),
            AiEvent::Retract,
            AiEvent::Tool("find_api_callers {\"api\":\"CreateFileW\"}".to_owned()),
            AiEvent::TurnStart,
            AiEvent::Delta("找到".to_owned()),
            AiEvent::Delta("两个函数。".to_owned()),
            AiEvent::Answer("找到两个函数。".to_owned()),
        ] {
            finished = apply_ai_event(&mut messages, &mut streaming, event);
        }
        assert!(finished);
        assert!(!streaming);
        assert_eq!(
            ai_roles_and_texts(&messages),
            vec![
                (AiRole::User, "哪些函数调用了 CreateFileW"),
                (AiRole::Tool, "find_api_callers {\"api\":\"CreateFileW\"}"),
                (AiRole::Assistant, "找到两个函数。"),
            ]
        );
    }

    /// The persistent worker answers a follow-up on the same event stream: its deltas
    /// must open a new bubble instead of appending to the previous answer.
    #[test]
    fn ai_follow_up_gets_its_own_bubble() {
        let mut messages = vec![AiMessage {
            role: AiRole::User,
            text: "第一个问题".to_owned(),
            open: false,
        }];
        let mut streaming = false;
        let mut finished = false;
        for event in [
            AiEvent::TurnStart,
            AiEvent::Delta("第一答".to_owned()),
            AiEvent::Answer("第一答".to_owned()),
        ] {
            finished = apply_ai_event(&mut messages, &mut streaming, event);
        }
        assert!(finished);
        messages.push(AiMessage {
            role: AiRole::User,
            text: "第二个问题".to_owned(),
            open: false,
        });
        finished = false;
        for event in [
            AiEvent::TurnStart,
            AiEvent::Delta("第二答".to_owned()),
            AiEvent::Answer("第二答".to_owned()),
        ] {
            finished = apply_ai_event(&mut messages, &mut streaming, event);
        }
        assert!(finished);
        assert!(!streaming);
        assert_eq!(
            ai_roles_and_texts(&messages),
            vec![
                (AiRole::User, "第一个问题"),
                (AiRole::Assistant, "第一答"),
                (AiRole::User, "第二个问题"),
                (AiRole::Assistant, "第二答"),
            ]
        );
    }

    /// `poll_ai` must keep the persistent worker's event channel after a finished answer:
    /// dropping it made every follow-up question stall on "Thinking".
    #[gpui_kit::test]
    fn ai_poll_keeps_the_worker_channel_for_follow_up(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        let (tx, rx) = std::sync::mpsc::channel::<AiEvent>();
        workspace.update(cx, |workspace, cx| {
            workspace.ai.messages.push(AiMessage {
                role: AiRole::User,
                text: "你好".to_owned(),
                open: false,
            });
            workspace.ai.events = Some(rx);
            workspace.ai.busy = true;
            workspace.ai.status = AiStatus::Thinking;
            for event in [
                AiEvent::TurnStart,
                AiEvent::Delta("你好！".to_owned()),
                AiEvent::Answer("你好！".to_owned()),
            ] {
                tx.send(event).expect("queue the first answer");
            }
            workspace.poll_ai(cx);
            assert!(!workspace.ai.busy);
            assert!(
                workspace.ai.events.is_some(),
                "the event channel must stay open for follow-up questions"
            );
            assert_eq!(
                ai_roles_and_texts(&workspace.ai.messages),
                vec![(AiRole::User, "你好"), (AiRole::Assistant, "你好！")]
            );

            workspace.ai.messages.push(AiMessage {
                role: AiRole::User,
                text: "第二个问题".to_owned(),
                open: false,
            });
            workspace.ai.busy = true;
            for event in [
                AiEvent::TurnStart,
                AiEvent::Delta("第二答".to_owned()),
                AiEvent::Answer("第二答".to_owned()),
            ] {
                tx.send(event).expect("queue the follow-up answer");
            }
            workspace.poll_ai(cx);
            assert!(!workspace.ai.busy);
            assert_eq!(
                ai_roles_and_texts(&workspace.ai.messages),
                vec![
                    (AiRole::User, "你好"),
                    (AiRole::Assistant, "你好！"),
                    (AiRole::User, "第二个问题"),
                    (AiRole::Assistant, "第二答"),
                ]
            );
        });
    }

    /// "New chat" used to blank the status line, which also hid the setup hint when no
    /// provider was configured. It now follows the sidebar's provider snapshot.
    #[gpui_kit::test]
    fn ai_new_chat_status_follows_the_provider_state(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        workspace.update(cx, |workspace, cx| {
            workspace.ai.configured = false;
            workspace.ai.messages.push(AiMessage {
                role: AiRole::Assistant,
                text: "旧回答".to_owned(),
                open: false,
            });
            workspace.ai.status = AiStatus::Thinking;
            workspace.ai.busy = true;
            workspace.ai_new_chat(cx);
            assert!(workspace.ai.messages.is_empty());
            assert!(!workspace.ai.busy);
            assert_eq!(workspace.ai.status, AiStatus::Disabled);

            workspace.ai.configured = true;
            workspace.ai.status = AiStatus::Thinking;
            workspace.ai_new_chat(cx);
            assert_eq!(workspace.ai.status, AiStatus::Empty);
        });
    }

    /// Finishing a turn must not turn the status into "Ready" while no provider is
    /// configured: the setup hint is the only useful next step then.
    #[gpui_kit::test]
    fn ai_poll_finish_does_not_claim_ready_without_a_provider(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        let (tx, rx) = std::sync::mpsc::channel::<AiEvent>();
        workspace.update(cx, |workspace, cx| {
            workspace.ai.configured = false;
            workspace.ai.events = Some(rx);
            workspace.ai.busy = true;
            workspace.ai.status = AiStatus::Thinking;
            tx.send(AiEvent::Answer("迟到的回答".to_owned()))
                .expect("queue the answer");
            workspace.poll_ai(cx);
            assert!(!workspace.ai.busy);
            assert_eq!(workspace.ai.status, AiStatus::Disabled);
        });
    }

    #[test]
    fn history_records_jumps_and_steps_both_ways() {
        let mut history = Vec::new();
        let mut ix = 0usize;
        for addr in [0x1000u64, 0x2000, 0x3000] {
            record_history(&mut history, &mut ix, Address(addr));
        }
        assert_eq!(history.len(), 3);
        assert_eq!(ix, 2);
        assert_eq!(
            step_history(&mut history, &mut ix, false),
            Some(Address(0x2000))
        );
        assert_eq!(
            step_history(&mut history, &mut ix, false),
            Some(Address(0x1000))
        );
        assert_eq!(step_history(&mut history, &mut ix, false), None);
        assert_eq!(
            step_history(&mut history, &mut ix, true),
            Some(Address(0x2000))
        );
        // A new jump after stepping back truncates the forward entries.
        record_history(&mut history, &mut ix, Address(0x9000));
        assert_eq!(
            history,
            vec![Address(0x1000), Address(0x2000), Address(0x9000)]
        );
        assert_eq!(ix, 2);
        // Repeating the current address does not grow the stack.
        record_history(&mut history, &mut ix, Address(0x9000));
        assert_eq!(history.len(), 3);
    }
    #[gpui_kit::test]
    fn switching_projects_carries_the_mcp_panel_state(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let old = cx.update(|cx| cx.new(Workspace::empty));
        old.update(cx, |workspace, _| {
            workspace.mcp.settings.read_only = true;
            workspace.mcp.settings.standard_port = false;
            workspace.mcp.settings.port = 9002;
            workspace.mcp.port_text = "9002".to_owned();
        });
        let carried = old.update(cx, |workspace, cx| workspace.take_mcp(cx));
        let new = cx.update(|cx| cx.new(Workspace::empty));
        new.update(cx, |workspace, cx| workspace.adopt_mcp(carried, cx));
        cx.update(|cx| {
            let state = new.read(cx);
            assert!(state.mcp.settings.read_only);
            assert_eq!(state.mcp.settings.effective_port(), 9002);
            assert_eq!(state.mcp.port_text, "9002");
            // The carried edits reach `gpui-state.json` through the shell's next flush.
            assert!(state.settings_dirty);
        });
    }

    #[gpui_kit::test]
    fn list_filter_narrows_rows_and_clears(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        cx.update(|cx| {
            workspace.update(cx, |workspace, _| {
                workspace.names = Arc::new(vec![
                    (0x1000, "main".to_owned()),
                    (0x2000, "printf".to_owned()),
                    (0x3000, "print_hex".to_owned()),
                ]);
                assert_eq!(workspace.rows_for("pane_names").len(), 3);
                workspace.set_filter("pane_names", "PRINT".to_owned());
                let rows = workspace.rows_for("pane_names");
                assert_eq!(rows.len(), 2);
                assert!(
                    rows.iter()
                        .all(|(_, text)| text.to_lowercase().contains("print"))
                );
                workspace.set_filter("pane_names", String::new());
                assert_eq!(workspace.rows_for("pane_names").len(), 3);
                assert_eq!(workspace.filter_of("pane_names"), "");
            });
        });
    }

    #[test]
    fn pseudo_identifiers_keep_names_and_printed_addresses() {
        let tokens = pseudo_identifiers("return sub_140001170(0x140036648, v1);");
        assert_eq!(tokens, vec!["return", "sub_140001170", "0x140036648", "v1"]);
    }

    #[test]
    fn auto_names_parse_back_to_addresses() {
        assert_eq!(
            crate::pseudo::labelled_address("sub_140001170").map(|addr| addr.0),
            Some(0x140001170)
        );
        assert_eq!(
            crate::pseudo::labelled_address("locret_10").map(|addr| addr.0),
            Some(0x10)
        );
        assert_eq!(crate::pseudo::labelled_address("main"), None);
        assert_eq!(crate::pseudo::labelled_address("sub_zz"), None);
    }

    #[test]
    fn a_statement_anchor_marks_every_instruction_inside_it() {
        let anchor = XrefAnchor::Statement {
            start: Address(0x1000),
            end: Some(Address(0x1008)),
        };
        assert_eq!(anchor.address(), Address(0x1000));
        assert!(anchor.matches(Address(0x1000)));
        assert!(anchor.matches(Address(0x1004)));
        assert!(!anchor.matches(Address(0x1008)));
        // An instruction anchor matches exactly one site.
        let instruction = XrefAnchor::Instruction(Address(0x2000));
        assert!(instruction.matches(Address(0x2000)));
        assert!(!instruction.matches(Address(0x2004)));
    }

    /// The listing's `X` asks about the string an instruction loads, not about the
    /// instruction itself: that is IDA's "xref to operand".
    #[test]
    fn listing_x_resolves_a_string_operand() {
        let path = std::path::Path::new("../../.tmp/notepad.rcraft");
        if !path.exists() {
            return;
        }
        let session = Session::open(path).expect("open project");
        let entries = session
            .all_xrefs(Some(recraft_analysis::XREF_DATA))
            .expect("xrefs");
        let found = entries.iter().find_map(|entry| {
            session
                .string_at(entry.to)
                .ok()
                .flatten()
                .map(|_| (entry.from, entry.to))
        });
        let (from, to) = found.expect("notepad has a data xref to a string");
        assert_eq!(
            operand_target(&session, from),
            to,
            "X on {:016X} must ask about the string at {:016X}",
            from.0,
            to.0
        );
    }

    /// A row of the window carries IDA's columns: direction arrow, one of the five
    /// type letters, the symbolised address and the text at the other end.
    #[gpui_kit::test]
    fn xref_rows_carry_a_label_text_and_type_letter(cx: &mut TestAppContext) {
        let path = std::path::Path::new("../../.tmp/notepad.rcraft");
        if !path.exists() {
            return;
        }
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(path, cx)));
        let data = Address::new(0x14002a7c0);
        let (rows, title) = cx.update(|cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.show_xrefs(
                    XrefRequest {
                        addr: data,
                        incoming: true,
                        origin: XrefOrigin::Decompile,
                        anchor: None,
                        name: None,
                        local: None,
                    },
                    cx,
                );
                (workspace.xrefs.clone(), workspace.xrefs_title.clone())
            })
        });
        assert_eq!(rows.len(), 1, "the string has one reference in notepad");
        let line = rows[0].1.as_str();
        assert!(
            line.starts_with(['▶', '↑', '↓']),
            "row starts with a direction arrow: {line:?}"
        );
        let letter = line.chars().nth(2).expect("type letter");
        assert!("pjorw".contains(letter), "IDA's type letters, got {line:?}");
        assert!(
            line.contains("  "),
            "address and text are separate: {line:?}"
        );
        assert!(
            line.contains("lea"),
            "the text column shows the instruction, not its bytes: {line:?}"
        );
        assert!(title.contains("14002A7C0"), "title: {title:?}");
    }

    #[cfg(feature = "kuna")]
    #[gpui_kit::test]
    fn kuna_backend_toggle_renders_the_kuna_pseudo_c(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let project = analyzed_corpus_project("kuna-gui");
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        workspace.update(cx, |workspace, cx| {
            workspace.jump_to(Address::new(0x140001040), cx);
        });
        let texts = |cx: &mut TestAppContext| -> Vec<String> {
            cx.update(|cx| {
                workspace
                    .read(cx)
                    .pseudo_view
                    .read_with(cx, |view, _| view.display_texts_for_test())
            })
        };
        let builtin = texts(cx);
        assert!(
            builtin.iter().any(|line| line.contains("arg1")),
            "built-in backend should render the ReCraft signature: {builtin:?}"
        );
        workspace.update(cx, |workspace, cx| workspace.toggle_kuna_backend(cx));
        let mut landed = false;
        for _ in 0..600 {
            landed = cx.update(|cx| workspace.update(cx, |workspace, cx| workspace.poll_kuna(cx)));
            if landed {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(landed, "Kuna toggle should finish in the background");
        let kuna = texts(cx);
        assert!(
            kuna.iter().any(|line| line.contains("add_leaf")),
            "Kuna backend should render the function: {kuna:?}"
        );
        assert!(
            kuna.iter().any(|line| line.contains("return a0 + a1;")),
            "Kuna output expected in the pane: {kuna:?}"
        );
        workspace.update(cx, |workspace, cx| workspace.toggle_kuna_backend(cx));
        let again = texts(cx);
        assert!(
            again.iter().any(|line| line.contains("arg1")),
            "toggling back restores the built-in output: {again:?}"
        );
        let _ = std::fs::remove_file(&project);
    }

    #[cfg(feature = "kuna")]
    #[gpui_kit::test]
    fn kuna_jump_runs_in_the_background_and_lands(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let project = analyzed_corpus_project("kuna-async");
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        workspace.update(cx, |workspace, _cx| {
            workspace.kuna_backend = true;
            workspace.analysis_cache.clear();
            workspace.kuna_cache.clear();
            workspace.kuna_job = None;
        });
        workspace.update(cx, |workspace, cx| {
            workspace.jump_to(Address::new(0x140001040), cx);
        });
        assert!(
            cx.update(|cx| workspace.read(cx).kuna_running()),
            "jump_to should start a background Kuna job instead of blocking"
        );
        let mut landed = false;
        for _ in 0..600 {
            landed = cx.update(|cx| workspace.update(cx, |workspace, cx| workspace.poll_kuna(cx)));
            if landed {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(landed, "the Kuna worker result should arrive");
        let texts = cx.update(|cx| {
            workspace
                .read(cx)
                .pseudo_view
                .read_with(cx, |view, _| view.display_texts_for_test())
        });
        assert!(
            texts.iter().any(|line| line.contains("return a0 + a1;")),
            "background Kuna output should land in the pane: {texts:?}"
        );
        let _ = std::fs::remove_file(&project);
    }

    #[cfg(feature = "kuna")]
    #[gpui_kit::test]
    fn kuna_parameter_rename_writes_back_and_undoes(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let project = analyzed_corpus_project("kuna-rename-arg");
        let func = Address::new(0x140001040);
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        workspace.update(cx, |workspace, cx| {
            workspace.kuna_backend = true;
            workspace.analysis_cache.clear();
            workspace.kuna_cache.clear();
            workspace.kuna_job = None;
            workspace.jump_to(func, cx);
        });
        assert!(
            wait_for_kuna_result(cx, &workspace),
            "initial Kuna result should land"
        );
        assert!(
            pseudo_texts(cx, &workspace)
                .iter()
                .any(|line| line.contains("return a0 + a1;"))
        );

        workspace.update(cx, |workspace, cx| {
            workspace.pseudo_view.update(cx, |view, _| {
                view.push_for_test(crate::pseudo::Command::RenameVariable {
                    addr: func,
                    from: "a0".to_owned(),
                    to: "left".to_owned(),
                });
            });
            workspace.handle_commands(cx);
        });
        let stored = cx.update(|cx| {
            workspace
                .read(cx)
                .session
                .as_ref()
                .unwrap()
                .local_var_names(func)
                .unwrap()
        });
        assert_eq!(
            stored.get("arg1").map(String::as_str),
            Some("left"),
            "a Kuna parameter rename must write the arg1 local alias: {stored:?}"
        );
        assert!(
            !cx.update(|cx| workspace.read(cx).kuna_running()),
            "an instant rename must not start a Kuna job"
        );
        assert!(
            cx.update(|cx| workspace.read(cx).kuna_cache.contains_key(&func.0)),
            "the optimistic body replaces the cached Kuna body"
        );
        let renamed = pseudo_texts(cx, &workspace);
        assert!(
            renamed
                .iter()
                .any(|line| line.contains("return left + a1;")),
            "the parameter name should change immediately, without waiting for Kuna: {renamed:?}"
        );
        assert!(
            !renamed.iter().any(|line| line.contains("a0")),
            "the old Kuna parameter spelling must be gone: {renamed:?}"
        );

        // The persisted alias must survive a real Kuna regeneration as well.
        workspace.update(cx, |workspace, cx| {
            workspace.kuna_cache.clear();
            workspace.reload(cx);
        });
        assert!(
            wait_for_kuna_result(cx, &workspace),
            "the persisted alias should regenerate through Kuna"
        );
        let regenerated = pseudo_texts(cx, &workspace);
        assert!(
            regenerated
                .iter()
                .any(|line| line.contains("return left + a1;")),
            "Kuna injection should reproduce the same rename: {regenerated:?}"
        );

        workspace.update(cx, |workspace, cx| workspace.undo(cx));
        assert!(
            wait_for_kuna_result(cx, &workspace),
            "undo should start a fresh Kuna job"
        );
        let restored = pseudo_texts(cx, &workspace);
        assert!(
            restored.iter().any(|line| line.contains("return a0 + a1;")),
            "undo should restore the Kuna parameter: {restored:?}"
        );
        let stored = cx.update(|cx| {
            workspace
                .read(cx)
                .session
                .as_ref()
                .unwrap()
                .local_var_names(func)
                .unwrap()
        });
        assert!(
            !stored.contains_key("arg1"),
            "undo must remove the alias: {stored:?}"
        );
        let _ = std::fs::remove_file(&project);
    }

    #[cfg(feature = "kuna")]
    #[gpui_kit::test]
    fn kuna_consecutive_renames_are_instant(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let project = analyzed_corpus_project("kuna-rename-twice");
        let func = Address::new(0x140001040);
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        workspace.update(cx, |workspace, cx| {
            workspace.kuna_backend = true;
            workspace.analysis_cache.clear();
            workspace.kuna_cache.clear();
            workspace.kuna_job = None;
            workspace.jump_to(func, cx);
        });
        assert!(wait_for_kuna_result(cx, &workspace));
        for (from, to) in [("a0", "left"), ("left", "right")] {
            workspace.update(cx, |workspace, cx| {
                workspace.pseudo_view.update(cx, |view, _| {
                    view.push_for_test(crate::pseudo::Command::RenameVariable {
                        addr: func,
                        from: from.to_owned(),
                        to: to.to_owned(),
                    });
                });
                workspace.handle_commands(cx);
            });
            assert!(
                !cx.update(|cx| workspace.read(cx).kuna_running()),
                "consecutive rename {from}->{to} must stay instant"
            );
            let texts = pseudo_texts(cx, &workspace);
            assert!(
                texts
                    .iter()
                    .any(|line| line.contains(&format!("return {to} + a1;"))),
                "the second rename should update the token map too: {texts:?}"
            );
        }
        let stored = cx.update(|cx| {
            workspace
                .read(cx)
                .session
                .as_ref()
                .unwrap()
                .local_var_names(func)
                .unwrap()
        });
        assert_eq!(stored.get("arg1").map(String::as_str), Some("right"));

        workspace.update(cx, |workspace, cx| {
            workspace.kuna_cache.clear();
            workspace.reload(cx);
        });
        assert!(wait_for_kuna_result(cx, &workspace));
        assert!(
            pseudo_texts(cx, &workspace)
                .iter()
                .any(|line| line.contains("return right + a1;")),
            "the final alias must survive real Kuna injection"
        );
        workspace.update(cx, |workspace, cx| workspace.undo(cx));
        assert!(wait_for_kuna_result(cx, &workspace));
        assert!(
            pseudo_texts(cx, &workspace)
                .iter()
                .any(|line| line.contains("return left + a1;")),
            "one undo returns to the first alias"
        );
        workspace.update(cx, |workspace, cx| workspace.undo(cx));
        assert!(wait_for_kuna_result(cx, &workspace));
        assert!(
            pseudo_texts(cx, &workspace)
                .iter()
                .any(|line| line.contains("return a0 + a1;")),
            "the second undo restores the original name"
        );
        let _ = std::fs::remove_file(&project);
    }

    #[cfg(feature = "kuna")]
    #[gpui_kit::test]
    fn kuna_local_rename_maps_to_the_builtin_identity(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let project = analyzed_corpus_project("kuna-rename-local");
        let func = Address::new(0x1400012a0); // loopy
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        workspace.update(cx, |workspace, cx| {
            workspace.kuna_backend = true;
            workspace.analysis_cache.clear();
            workspace.kuna_cache.clear();
            workspace.kuna_job = None;
            workspace.jump_to(func, cx);
        });
        assert!(wait_for_kuna_result(cx, &workspace));
        assert!(
            has_token(&pseudo_texts(cx, &workspace), "v1"),
            "Kuna's v1 should be visible before the rename"
        );

        workspace.update(cx, |workspace, cx| {
            workspace.pseudo_view.update(cx, |view, _| {
                view.push_for_test(crate::pseudo::Command::RenameVariable {
                    addr: func,
                    from: "v1".to_owned(),
                    to: "step_count".to_owned(),
                });
            });
            workspace.handle_commands(cx);
        });
        let stored = cx.update(|cx| {
            workspace
                .read(cx)
                .session
                .as_ref()
                .unwrap()
                .local_var_names(func)
                .unwrap()
        });
        assert_eq!(
            stored.get("v4").map(String::as_str),
            Some("step_count"),
            "Kuna v1 must map through the binding to ReCraft's v4: {stored:?}"
        );
        assert!(
            !cx.update(|cx| workspace.read(cx).kuna_running()),
            "the instant local rename must not start a Kuna job"
        );
        assert!(
            has_token(&pseudo_texts(cx, &workspace), "step_count"),
            "the Kuna output should switch to the ReCraft alias immediately"
        );

        // The alias is written with ReCraft's identity, so the built-in backend
        // must show it too (and tolerate a round trip back through Kuna).
        workspace.update(cx, |workspace, cx| workspace.toggle_kuna_backend(cx));
        assert!(
            has_token(&pseudo_texts(cx, &workspace), "step_count"),
            "the built-in backend should show the same alias"
        );
        workspace.update(cx, |workspace, cx| workspace.toggle_kuna_backend(cx));
        assert!(wait_for_kuna_result(cx, &workspace));
        assert!(
            has_token(&pseudo_texts(cx, &workspace), "step_count"),
            "returning to Kuna should keep the alias"
        );

        workspace.update(cx, |workspace, cx| workspace.undo(cx));
        assert!(wait_for_kuna_result(cx, &workspace));
        let restored = pseudo_texts(cx, &workspace);
        assert!(
            has_token(&restored, "v1"),
            "undo restores Kuna's original spelling: {restored:?}"
        );
        assert!(
            !has_token(&restored, "step_count"),
            "undo removes the alias: {restored:?}"
        );
        let _ = std::fs::remove_file(&project);
    }

    #[cfg(feature = "kuna")]
    #[gpui_kit::test]
    fn kuna_unbound_rename_uses_native_key_and_undoes(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let project = analyzed_corpus_project("kuna-unbound");
        let func = Address::new(0x1400010b0); // bytes_op: Kuna v1 is not uniquely bound
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        workspace.update(cx, |workspace, cx| {
            workspace.kuna_backend = true;
            workspace.analysis_cache.clear();
            workspace.kuna_cache.clear();
            workspace.kuna_job = None;
            workspace.jump_to(func, cx);
        });
        assert!(wait_for_kuna_result(cx, &workspace));
        let unbound_key = cx.update(|cx| {
            workspace.read(cx).kuna_cache.get(&func.0).and_then(|body| {
                body.symbols
                    .iter()
                    .find(|symbol| symbol.display_name == "v1" && symbol.binding.is_none())
                    .and_then(|symbol| symbol.native_key.clone())
            })
        });
        let Some(key) = unbound_key else {
            panic!("bytes_op's unbound Kuna v1 should carry a native key");
        };
        assert!(key.starts_with("kuna:reg:"), "native key: {key}");

        workspace.update(cx, |workspace, cx| {
            workspace.pseudo_view.update(cx, |view, _| {
                view.push_for_test(crate::pseudo::Command::RenameVariable {
                    addr: func,
                    from: "v1".to_owned(),
                    to: "step_count".to_owned(),
                });
            });
            workspace.handle_commands(cx);
        });
        let stored = cx.update(|cx| {
            workspace
                .read(cx)
                .session
                .as_ref()
                .unwrap()
                .local_var_names(func)
                .unwrap()
        });
        assert_eq!(
            stored.get(&key).map(String::as_str),
            Some("step_count"),
            "the native key stores the Kuna-only rename in ReCraft's alias table: {stored:?}"
        );
        assert!(
            !cx.update(|cx| workspace.read(cx).kuna_running()),
            "the instant native rename must not start a Kuna job"
        );
        let renamed = pseudo_texts(cx, &workspace);
        assert!(
            has_token(&renamed, "step_count"),
            "Kuna should print the native alias immediately: {renamed:?}"
        );
        assert!(
            !has_token(&renamed, "v1"),
            "the old Kuna name should be gone: {renamed:?}"
        );

        // A real regeneration must still apply the native alias through the adapter.
        workspace.update(cx, |workspace, cx| {
            workspace.kuna_cache.clear();
            workspace.reload(cx);
        });
        assert!(
            wait_for_kuna_result(cx, &workspace),
            "the native alias should regenerate through Kuna"
        );
        let regenerated = pseudo_texts(cx, &workspace);
        assert!(
            has_token(&regenerated, "step_count") && !has_token(&regenerated, "v1"),
            "Kuna injection should reproduce the native alias: {regenerated:?}"
        );

        workspace.update(cx, |workspace, cx| workspace.undo(cx));
        assert!(
            wait_for_kuna_result(cx, &workspace),
            "undoing the native alias should regenerate Kuna"
        );
        let restored = pseudo_texts(cx, &workspace);
        assert!(
            has_token(&restored, "v1"),
            "undo should restore Kuna's original name: {restored:?}"
        );
        assert!(
            !has_token(&restored, "step_count"),
            "undo should remove the native alias: {restored:?}"
        );
        let _ = std::fs::remove_file(&project);
    }

    #[cfg(feature = "kuna")]
    #[gpui_kit::test]
    fn kuna_rename_without_any_binding_reports_instead_of_writing(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let project = analyzed_corpus_project("kuna-no-key");
        let func = Address::new(0x140001040);
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        workspace.update(cx, |workspace, cx| {
            workspace.kuna_backend = true;
            workspace.analysis_cache.clear();
            workspace.kuna_cache.clear();
            workspace.kuna_job = None;
            workspace.jump_to(func, cx);
        });
        assert!(wait_for_kuna_result(cx, &workspace));
        workspace.update(cx, |workspace, _| {
            workspace
                .kuna_cache
                .get_mut(&func.0)
                .expect("the Kuna body is cached")
                .symbols
                .push(PseudoSymbol {
                    display_name: "ghost".to_owned(),
                    variable: 0,
                    binding: None,
                    native_key: None,
                });
        });
        workspace.update(cx, |workspace, cx| {
            workspace.pseudo_view.update(cx, |view, _| {
                view.push_for_test(crate::pseudo::Command::RenameVariable {
                    addr: func,
                    from: "ghost".to_owned(),
                    to: "phantom".to_owned(),
                });
            });
            workspace.handle_commands(cx);
        });
        let stored = cx.update(|cx| {
            workspace
                .read(cx)
                .session
                .as_ref()
                .unwrap()
                .local_var_names(func)
                .unwrap()
        });
        assert!(
            !stored.values().any(|name| name == "phantom"),
            "a variable with neither a binding nor a native key must not write: {stored:?}"
        );
        assert!(
            !cx.update(|cx| workspace.read(cx).kuna_running()),
            "a refused rename must not start another Kuna job"
        );
        let log = cx.update(|cx| workspace.read(cx).log_rows(Lang::Zh));
        assert!(
            log.iter()
                .any(|(_, line)| line.contains("可写回 ReCraft 的绑定")),
            "the refusal should explain itself in the Output log: {log:?}"
        );
        let _ = std::fs::remove_file(&project);
    }

    #[cfg(feature = "kuna")]
    #[gpui_kit::test]
    fn kuna_comment_writes_back_and_undoes(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let project = analyzed_corpus_project("kuna-comment");
        let func = Address::new(0x140001040);
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        workspace.update(cx, |workspace, cx| {
            workspace.kuna_backend = true;
            workspace.analysis_cache.clear();
            workspace.kuna_cache.clear();
            workspace.kuna_job = None;
            workspace.jump_to(func, cx);
        });
        assert!(wait_for_kuna_result(cx, &workspace));
        let row_addr = cx.update(|cx| {
            workspace
                .read(cx)
                .pseudo
                .iter()
                .find(|(_, text)| text.contains("return a0 + a1;"))
                .map(|(addr, _)| Address::new(*addr))
                .expect("the Kuna return row has an address")
        });
        workspace.update(cx, |workspace, cx| {
            workspace.pseudo_view.update(cx, |view, _| {
                view.push_for_test(crate::pseudo::Command::Trailing(
                    row_addr,
                    "reviewed".to_owned(),
                ));
            });
            workspace.handle_commands(cx);
        });
        let stored = cx.update(|cx| {
            workspace
                .read(cx)
                .session
                .as_ref()
                .unwrap()
                .comment_at(row_addr, recraft_core::CommentKind::Pseudo)
                .unwrap()
        });
        assert_eq!(stored.as_deref(), Some("reviewed"));
        assert!(
            !cx.update(|cx| workspace.read(cx).kuna_running()),
            "editing a trailing comment must not start a Kuna job"
        );
        assert!(
            cx.update(|cx| workspace.read(cx).kuna_cache.contains_key(&func.0)),
            "the cached Kuna body should survive a comment edit"
        );
        let texts = pseudo_texts(cx, &workspace);
        assert!(
            texts
                .iter()
                .any(|line| line.contains("return a0 + a1;") && line.contains("// reviewed")),
            "the comment should be a trailing overlay on the return row: {texts:?}"
        );
        assert!(
            !texts.iter().any(|line| line.contains("/* reviewed */")),
            "the comment must not be injected as a block comment above the row: {texts:?}"
        );

        workspace.update(cx, |workspace, cx| workspace.undo(cx));
        assert!(wait_for_kuna_result(cx, &workspace));
        let texts = pseudo_texts(cx, &workspace);
        assert!(
            !texts.iter().any(|line| line.contains("reviewed")),
            "undo should remove the Kuna comment: {texts:?}"
        );
        let stored = cx.update(|cx| {
            workspace
                .read(cx)
                .session
                .as_ref()
                .unwrap()
                .comment_at(row_addr, recraft_core::CommentKind::Pseudo)
                .unwrap()
        });
        assert!(stored.is_none() || stored.as_deref() == Some(""));
        let _ = std::fs::remove_file(&project);
    }

    #[cfg(feature = "kuna")]
    #[gpui_kit::test]
    fn kuna_stack_binding_routes_to_rename_var(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let project = analyzed_corpus_project("kuna-stack-binding");
        let func = Address::new(0x140001040);
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        workspace.update(cx, |workspace, cx| {
            workspace.kuna_backend = true;
            workspace.analysis_cache.clear();
            workspace.kuna_cache.clear();
            workspace.kuna_job = None;
            workspace.jump_to(func, cx);
        });
        assert!(wait_for_kuna_result(cx, &workspace));
        // Routing test with a synthetic stack binding: corpus.exe has no stack
        // variable that the conservative address mapping binds, so borrow the
        // add_leaf body and give it one. Adapter tests cover the real mapping.
        workspace.update(cx, |workspace, _| {
            let body = workspace
                .kuna_cache
                .get_mut(&func.0)
                .expect("the current Kuna body is cached");
            body.symbols.push(PseudoSymbol {
                display_name: "buf".to_owned(),
                variable: 0,
                binding: Some(PseudoBinding::Stack { offset: 0x20 }),
                native_key: None,
            });
        });
        workspace.update(cx, |workspace, cx| {
            workspace.pseudo_view.update(cx, |view, _| {
                view.push_for_test(crate::pseudo::Command::RenameVariable {
                    addr: func,
                    from: "buf".to_owned(),
                    to: "buffer".to_owned(),
                });
            });
            workspace.handle_commands(cx);
        });
        let stack = cx.update(|cx| {
            workspace
                .read(cx)
                .session
                .as_ref()
                .unwrap()
                .var_names(func)
                .unwrap()
        });
        assert_eq!(
            stack.get(&0x20i64).map(String::as_str),
            Some("buffer"),
            "a Stack binding must route to RenameVar with ReCraft's offset: {stack:?}"
        );
        assert!(
            wait_for_kuna_result(cx, &workspace),
            "the reload after a stack rename should land"
        );
        let _ = std::fs::remove_file(&project);
    }

    #[cfg(feature = "kuna")]
    #[gpui_kit::test]
    fn kuna_data_label_rename_writes_through_rename(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let project = analyzed_corpus_project("kuna-data-label");
        let func = Address::new(0x1400011e0); // corpus_counter_bump uses dat_140003028
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        workspace.update(cx, |workspace, cx| {
            workspace.kuna_backend = true;
            workspace.analysis_cache.clear();
            workspace.kuna_cache.clear();
            workspace.kuna_job = None;
            workspace.jump_to(func, cx);
        });
        assert!(wait_for_kuna_result(cx, &workspace));
        assert!(
            pseudo_texts(cx, &workspace)
                .iter()
                .any(|line| line.contains("dat_140003028")),
            "the Kuna body should show the default data label"
        );
        for (from, to) in [("dat_140003028", "g_counter"), ("g_counter", "g_total")] {
            workspace.update(cx, |workspace, cx| {
                workspace.pseudo_view.update(cx, |view, _| {
                    view.push_for_test(crate::pseudo::Command::RenameVariable {
                        addr: func,
                        from: from.to_owned(),
                        to: to.to_owned(),
                    });
                });
                workspace.handle_commands(cx);
            });
            assert!(
                !cx.update(|cx| workspace.read(cx).kuna_running()),
                "data label rename {from}->{to} must stay instant"
            );
            let texts = pseudo_texts(cx, &workspace);
            assert!(
                texts.iter().any(|line| line.contains(to)),
                "Kuna should immediately print {to}: {texts:?}"
            );
            assert!(
                !texts.iter().any(|line| line.contains(from)),
                "the old data label {from} should be gone immediately: {texts:?}"
            );
        }
        let named = cx.update(|cx| {
            workspace
                .read(cx)
                .session
                .as_ref()
                .unwrap()
                .name_at(Address::new(0x140003028))
                .unwrap()
        });
        assert_eq!(
            named.as_deref(),
            Some("g_total"),
            "a Kuna data label rename must write Rename at the parsed address"
        );
        workspace.update(cx, |workspace, cx| {
            workspace.kuna_cache.clear();
            workspace.reload(cx);
        });
        assert!(
            wait_for_kuna_result(cx, &workspace),
            "the renamed data label should survive a real Kuna run"
        );
        let renamed = pseudo_texts(cx, &workspace);
        assert!(
            renamed.iter().any(|line| line.contains("g_total")),
            "Kuna should inject the persisted data label name: {renamed:?}"
        );
        assert!(
            !renamed.iter().any(|line| line.contains("dat_140003028")),
            "the default data label should be gone: {renamed:?}"
        );
        let _ = std::fs::remove_file(&project);
    }

    #[cfg(feature = "kuna")]
    #[gpui_kit::test]
    fn kuna_same_line_data_label_rename_preserves_other_tokens(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let project = analyzed_corpus_project("kuna-data-label-same-line");
        let func = Address::new(0x140001270); // float_math uses two data labels on one line
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        workspace.update(cx, |workspace, cx| {
            workspace.kuna_backend = true;
            workspace.analysis_cache.clear();
            workspace.kuna_cache.clear();
            workspace.kuna_job = None;
            workspace.jump_to(func, cx);
        });
        assert!(wait_for_kuna_result(cx, &workspace));
        let initial = pseudo_texts(cx, &workspace);
        assert!(
            initial
                .iter()
                .any(|line| { line.contains("dat_140002044") && line.contains("dat_140002040") }),
            "the Kuna body should show both same-line data labels: {initial:?}"
        );
        for (from, to, untouched) in [
            ("dat_140002044", "g_scale", "dat_140002040"),
            ("dat_140002040", "g_bias", "g_scale"),
        ] {
            workspace.update(cx, |workspace, cx| {
                workspace.pseudo_view.update(cx, |view, _| {
                    view.push_for_test(crate::pseudo::Command::RenameVariable {
                        addr: func,
                        from: from.to_owned(),
                        to: to.to_owned(),
                    });
                });
                workspace.handle_commands(cx);
            });
            assert!(
                !cx.update(|cx| workspace.read(cx).kuna_running()),
                "same-line data label rename {from}->{to} must stay instant"
            );
            let texts = pseudo_texts(cx, &workspace);
            let line = texts
                .iter()
                .find(|line| line.contains(to))
                .unwrap_or_else(|| panic!("{to} should be printed: {texts:?}"));
            assert!(
                line.contains(untouched),
                "renaming {from} must not disturb the other label {untouched}: {line}"
            );
            assert!(
                !line.contains(from),
                "the old label {from} should be gone immediately: {line}"
            );
        }
        let _ = std::fs::remove_file(&project);
    }

    #[cfg(feature = "kuna")]
    #[gpui_kit::test]
    fn kuna_crackme_main_data_labels_rename_instantly(cx: &mut TestAppContext) {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/real/crackme/crackme.exe");
        let Ok(bytes) = std::fs::read(&fixture) else {
            // The real crackme binary is a local corpus fixture, like the other
            // real-binary gates.
            return;
        };
        cx.update(gpui_kit::init);
        let project = analyzed_binary_project("kuna-crackme-main-data", &bytes);
        let func = Address::new(0x140001010); // main
        let workspace = cx.update(|cx| cx.new(|cx| Workspace::open(&project, cx)));
        workspace.update(cx, |workspace, cx| {
            workspace.kuna_backend = true;
            workspace.analysis_cache.clear();
            workspace.kuna_cache.clear();
            workspace.kuna_job = None;
            workspace.jump_to(func, cx);
        });
        assert!(wait_for_kuna_result(cx, &workspace));
        let initial = pseudo_texts(cx, &workspace);
        assert!(
            initial
                .iter()
                .any(|line| line.contains("dat_140018380") && line.contains("dat_1400183a0")),
            "main should show both data labels on the same line: {initial:?}"
        );
        for (from, to, untouched) in [
            ("dat_1400183a0", "g_target", "dat_140018380"),
            ("dat_140018380", "g_key", "g_target"),
        ] {
            workspace.update(cx, |workspace, cx| {
                workspace.pseudo_view.update(cx, |view, _| {
                    view.push_for_test(crate::pseudo::Command::RenameVariable {
                        addr: func,
                        from: from.to_owned(),
                        to: to.to_owned(),
                    });
                });
                workspace.handle_commands(cx);
            });
            assert!(
                !cx.update(|cx| workspace.read(cx).kuna_running()),
                "crackme main rename {from}->{to} must stay instant"
            );
            let texts = pseudo_texts(cx, &workspace);
            let line = texts
                .iter()
                .find(|line| line.contains(to))
                .unwrap_or_else(|| panic!("{to} should be printed: {texts:?}"));
            assert!(
                line.contains(untouched),
                "renaming {from} must not disturb {untouched}: {line}"
            );
            assert!(
                !line.contains(from),
                "the old label {from} should be gone immediately: {line}"
            );
        }
        let _ = std::fs::remove_file(&project);
    }
}
