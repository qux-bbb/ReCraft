<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# ADR-020: Kuna 反编译库成为默认反编译后端

- Status: Accepted
- Date: 2026-12-29
- Supersedes: the default-backend part of ADR-005; revises DESIGN §0 decision 7 and §7.5
- Source: `docs/REPORT-2026-12-28-kuna-library-spike.md`

## Context

2026-12-27 起，ReCraft 的解码已统一到 vendored Kuna SLEIGH（x86/x64 与 AArch64）。
调研发现上游 Kuna 还包含完整的 Rust 反编译库（Apache-2.0）。spike 证明：

- `kuna-decomp` / `kuna-analysis` / `kuna-console` 可以作为进程内 Rust 库接入，不依赖外部
  可执行文件；
- Kuna 的输出带行映射与 token 源映射，能满足 ReCraft 的地址回溯；
- 把 ReCraft 的函数名/边界、全局/导入名、用户原型、注释、用户结构体与 `apply-type` 绑定
  经 assertions 注入后，notepad/crackme/Go/ELF/AArch64 抽样中 Kuna 的输出更紧凑、类型与 API
  名更完整，样本中无函数错误、无 goto 回退（详见 spike 报告）；
- 许可证兼容：Kuna 与 Ghidra 规格为 Apache-2.0，已在 `vendor/kuna-decompiler` 与 `NOTICE`
  中保留归属；`cargo deny check licenses` 通过。

自研 `recraft-ir` / `recraft-decompile` 的优势转为产品集成与回退能力，不再是默认引擎的
必要条件。继续双线维护默认引擎成本高且收益递减。

## Decision

1. `recraft-cli` 与 `recraft-ui` 的默认 Cargo feature 启用 `kuna`，默认反编译后端为
   **进程内 Kuna 库**（`--backend kuna` 默认；GUI 启动即 Kuna）。
2. 自研 `recraft-ir` / `recraft-decompile` 保留：
   - CLI `--backend recraft` 可显式回退；
   - `--no-default-features` 构建完全不包含 Kuna 的内置后端版本；
   - 构建带 Kuna 时可用 `RECRAFT_BACKEND=recraft` 或 `RECRAFT_KUNA_BACKEND=0` 启动内置后端。
   - CLI 的 `--structured`/`--l2` 是 ReCraft 层级渲染器：未显式指定 `--backend` 时沿用内置
     后端（保持旧脚本兼容）；显式 `--backend kuna` 与它们同用仍会被拒绝。
3. ReCraft 的 Session、项目文件、journal、用户编辑、UI、MCP、AI 仍是产品数据源；Kuna 只负责
   伪 C 生成，用户数据通过 assertions 注入，Kuna 结果按函数缓存并在编辑/分析后失效。
4. 测试在 `cfg(test)` 下仍以内置后端为默认，既有 ReCraft 断言继续有效；Kuna 行为由显式
   打开的 feature 测试覆盖。

## Consequences

- 默认构建需要编译并嵌入 Kuna 反编译子集与 x86/AArch64 规格（体积与编译时间增加）；
  `--no-default-features` 保留轻量构建路径。
- 上游 Kuna 不是 crates.io 稳定 API；固定 vendored 提交/标签，升级需重新跑注入、语料与 UI
  回归。
- 少数能力仍是回退边界：非栈局部改名采用地址重叠的保守映射；Kuna 自己的 IR 不对外暴露，
  若未来要改用它做分析而非仅输出，需要重新评估 `recraft-ir` 的职责。
- 一旦 Kuna 与内置后端输出不一致，质量诊断以 ReCraft 的 golden/lint 和人工审查为准；
  内置后端在迁移期作为对照与保险保留。
