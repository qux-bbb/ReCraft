// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Chinese renditions of the catalog descriptions, for the GUI's MCP panel.
//!
//! `tools/list` stays English: the description a client (and the model behind it) reads is
//! the wire contract, and one installation serves clients of any language. This module is
//! presentation text only — the panel shows these when the UI language is Chinese, and falls
//! back to the protocol text for any name without an entry (the coverage tests below make
//! such a gap a bug rather than a design).
//!
//! Keys are the advertised tool names; parameter names inside backticks are the real schema
//! keys and stay English, because a reader has to type them.

use crate::catalog;

/// Tool names this module translates, in advertisement order, so a missing or extra entry is
/// easy to spot against [`catalog`] (`true` advertises the whole surface). Test-only: the
/// table's job in a build is to answer [`description_zh`], and the list exists to prove it
/// covers the surface.
#[cfg(test)]
const NAMES: [&str; 26] = [
    "list_functions",
    "get_disassembly",
    "get_pseudocode",
    "xrefs_to",
    "xrefs_from",
    "list_strings",
    "list_imports",
    "list_exports",
    "get_metadata",
    "callgraph",
    "search_bytes",
    "function_summary",
    "find_api_callers",
    "open_program",
    "list_instances",
    "use_instance",
    "save_project",
    "close_instance",
    "rename",
    "set_comment",
    "set_prototype",
    "apply_type",
    "define_function",
    "define_struct",
    "batch",
    "undo",
];

/// The Chinese description of the tool `name`, when one exists.
pub fn description_zh(name: &str) -> Option<&'static str> {
    let text = match name {
        "list_functions" => {
            "列出已发现的函数及其名字与范围。`filter` 在 `offset`/`limit` 之前生效；结果报告 \
             `total`、`truncated` 与 `next_offset`——把它作为 `offset` 传回即可读下一页。"
        }
        "get_disassembly" => {
            "从某个地址开始的反汇编清单：指令、内嵌字符串、带类型的数据项与原始字节（与 GUI \
             显示的一致）。"
        }
        "get_pseudocode" => {
            "包含该地址的函数的伪 C 代码（L0/L1/L2，默认 L2）。长函数按页截断；用 \
             `next_start_line` 作为 `startLine` 读后续页。"
        }
        "xrefs_to" => {
            "指向某个地址的引用；用 `offset`/`limit` 分页，并报告 \
             `total`/`truncated`/`next_offset`。"
        }
        "xrefs_from" => {
            "从某个地址发出的引用；用 `offset`/`limit` 分页，并报告 \
             `total`/`truncated`/`next_offset`。"
        }
        "list_strings" => {
            "已提取的字符串及其编码与地址。`filter` 在 `offset`/`limit` 之前生效；结果报告 \
             `total`、`truncated` 与 `next_offset`。"
        }
        "list_imports" => "导入的模块与函数（IAT 地址）。",
        "list_exports" => {
            "导出表（DLL 对外入口）：名字、序号、地址、转发目标。`filter` 在 `offset`/`limit` \
             之前生效。"
        }
        "get_metadata" => {
            "镜像元数据：格式、架构、镜像基址、入口点、尺寸、子系统、时间戳、节、计数与解析器警告。"
        }
        "callgraph" => {
            "由已持久化的调用引用得出的函数级调用图。`nodes` 与 `edges` 都用 `offset`/`limit` \
             分页，并报告 `node_total`/`edge_total`。"
        }
        "search_bytes" => {
            "在已映射的可读段里搜索字节模式（十六进制或 ASCII）。`total` 是已检查到的命中数，\
             不代表实际存在的总数。"
        }
        "function_summary" => {
            "单个函数的紧凑摘要：范围、指令数、原型、调用者、被调用者、引用到的字符串、API 标签。"
        }
        "find_api_callers" => "调用某个导入 API 的函数（名字子串，例如 'CreateFileW'）。",
        "open_program" => {
            "把一个 PE/ELF 二进制（上限 1 GiB）导入新工程，或打开已有的 .rcraft 工程，并把它设为活动\
             实例。新导入会跑函数发现、交叉引用与字符串提取。不传 `project` 时数据库落在按用户的 ReCraft\
             目录（Windows 上是 `%LOCALAPPDATA%\\ReCraft\\projects`），以二进制名命名，所以再次打开同一\
             程序会复用用户改过的名字与注释。`path` 与 `project` 默认可以是服务器进程有权访问的任意\
             路径；通过 `--allow-dir` 或 MCP 面板限制目录后，必须位于允许的目录内。\
             `analyze: true` 会对已存在于磁盘上的工程重跑发现。对已打开的工程再调用一次只是切换到那个实例。"
        }
        "list_instances" => {
            "列出已打开的工程：id、数据库路径、格式/架构、入口点、函数与字符串数量，以及哪个是活动\
             实例。其他工具都接受可选的 `instance` 参数，取这些 id 之一。"
        }
        "use_instance" => {
            "把某个已打开的工程设为活动实例，之后不带 `instance` 参数的调用都作用于它。"
        }
        "save_project" => {
            "对工程数据库做检查点（flush WAL）；当 `path` 指向另一个文件时，在那里写一份一致的副本\
             （SQLite VACUUM INTO）。默认写到按用户的 ReCraft 目录。`path` 默认可以是服务器进程有权访问的\
             任意路径（配置允许目录后仅限这些目录）且尚不存在，副本不会修改已打开的工程。"
        }
        "close_instance" => {
            "关闭一个已打开的工程并释放它的数据库句柄。工程文件保留在磁盘上，之后 open_program 可以\
             再次打开它。"
        }
        "rename" => {
            "通过可撤销的命令总线重命名该地址（函数、数据、导入）。`name: null` 清除用户名。重名或\
             保留名会失败。可撤销。"
        }
        "set_comment" => "设置或清除某个地址上的注释。`text: null` 删除。可撤销。",
        "set_prototype" => "设置或清除函数的 C 原型。`text: null` 删除。可撤销。",
        "apply_type" => {
            "把用户定义的结构体布局绑定到某个函数参数槽（0 = 第一个参数）。`struct: null` 清除绑定；\
             布局需先用 `define_struct` 定义。可撤销。"
        }
        "define_function" => "在 `start` 处定义（或调整）一个函数，`end` 为开区间。可撤销。",
        "define_struct" => {
            "定义或替换一个用户结构体布局（`apply_type` 的另一半）。字段可以写成 \
             \"offset:name:kind\" 字符串，或 {offset,name,kind} 对象；偏移与大小可写十进制或 0x \
             十六进制。可撤销。"
        }
        "batch" => {
            "把多条命令作为一个 journal 批次执行：要么全部生效，要么一条都不生效，单次 `undo` 可整体\
             回退。每一项可以是批处理脚本命令（{\"type\": \"rename\", \"addr\": ..., \"name\": ...}，\
             语法同 `recraft-cli batch`），也可以是 {\"tool\": ..., \"arguments\": {...}}。"
        }
        "undo" => {
            "回退最新的一条已记入 journal 的命令（或批次），并报告回退了哪些记录。`dryRun` 只显示将要\
             回退的内容；`seq` 要求该记录是最新应用的记录。"
        }
        _ => return None,
    };
    Some(text)
}

/// The panel's rows: `(name, description)` in the requested language, with the protocol text
/// as the fallback for any name without a translation.
pub fn catalog_localized(write: bool, zh: bool) -> Vec<(String, String)> {
    catalog(write)
        .into_iter()
        .map(|(name, english)| {
            let text = match zh {
                true => description_zh(&name).map(str::to_owned),
                false => None,
            }
            .unwrap_or(english);
            (name, text)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_advertised_tool_has_chinese_text() {
        for write in [false, true] {
            for (name, _) in catalog(write) {
                let text = description_zh(&name).expect("every tool has a Chinese description");
                assert!(!text.is_empty(), "{name} has an empty Chinese description");
                // The table is written with `\` continuations; a stray one would show up as
                // doubled whitespace or a leading/trailing space in the panel.
                assert!(!text.contains("  "), "{name} has doubled spaces: {text}");
                assert_eq!(text.trim(), text, "{name} has outer whitespace: {text}");
            }
        }
        assert!(description_zh("no_such_tool").is_none());
    }

    #[test]
    fn escapes_and_parameter_names_survive_the_translation() {
        // A Windows path must keep single backslashes, and the JSON examples keep their
        // quotes: both are read as code by whoever configures the client.
        assert!(
            description_zh("open_program")
                .expect("translated")
                .contains(r"%LOCALAPPDATA%\ReCraft\projects")
        );
        assert!(
            description_zh("batch")
                .expect("translated")
                .contains(r#"{"tool": ..., "arguments": {...}}"#)
        );
        assert!(
            description_zh("define_struct")
                .expect("translated")
                .contains(r#""offset:name:kind""#)
        );
    }

    #[test]
    fn the_table_matches_the_advertised_surface_exactly() {
        let mut advertised: Vec<String> = catalog(true).into_iter().map(|(name, _)| name).collect();
        advertised.sort_unstable();
        let mut translated: Vec<String> = NAMES.iter().map(|name| (*name).to_owned()).collect();
        translated.sort_unstable();
        assert_eq!(
            translated, advertised,
            "a tool was added or removed without a Chinese description"
        );
    }

    #[test]
    fn the_panel_switches_language_and_keeps_the_protocol_text_as_fallback() {
        let english = catalog(true)
            .into_iter()
            .find(|(name, _)| name == "list_imports")
            .expect("list_imports is advertised")
            .1;
        let chinese = catalog_localized(true, true)
            .into_iter()
            .find(|(name, _)| name == "list_imports")
            .expect("localized rows keep every tool")
            .1;
        assert_eq!(chinese, "导入的模块与函数（IAT 地址）。");
        assert_ne!(chinese, english);
        // English rows are the wire text, unchanged.
        let wire = catalog_localized(true, false)
            .into_iter()
            .find(|(name, _)| name == "list_imports")
            .expect("English rows keep every tool")
            .1;
        assert_eq!(wire, english);
    }
}
