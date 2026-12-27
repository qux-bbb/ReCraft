# ReCraft 接入 Kuna 反编译器可行性调研

日期：2026-12-27  
范围：只调研、不改产品代码；未改 `Cargo.toml` / `Cargo.lock`。  
方法：浅克隆上游到系统临时目录，阅读源码/文档，对官方 v1.1025 Windows 发布包做冒烟实验，并用 `cargo metadata`、`cargo check`、`cargo deny` 核对依赖与许可证。完整说明见第 11 节。

## 1. 结论摘要

1. **上游是活跃且统一的代码库，不是“只有 SLEIGH 运行时”的库。** 截至 2026-12-27，`main` 与最新标签 `v1.1025` 都指向 `5e8f99d69ea16ba9064c5769cb9459dafd8e8de0`；ReCraft 的 `vendor/kuna` 正是这个提交的三个解码 crate。完整上游另有 `kuna-decomp`、`kuna-analysis`、`kuna-console`、`kuna-cli` 等，具备完整反编译、加载分析、项目导出和交叉引用能力。
2. **许可证不构成障碍。** Kuna 上游自身是 **Apache-2.0**，不是 AGPL；Apache-2.0 在 ReCraft 的依赖白名单内，也能与 AGPL-3.0-only 组合分发。用 ReCraft 的 `deny.toml`（临时副本）实际跑上游依赖图，`cargo deny check licenses` 退出码 0（`licenses ok`）。需要补 `NOTICE`、保留 Apache 声明并标注本地修改。
3. **接入形态：先 CLI/子进程，库嵌入作为第二阶段。** `kuna decompile --json` 已在进程内完成加载与反编译，输出可直接消费的 JSON；`--tokens` 还给出每个 token 的指令地址、函数、变量、全局、类型等关联。Rust 库路径存在（`kuna-console`/`kuna-analysis`/`kuna-decomp` 都可作为库依赖），但没有“传一个函数，返回这个 JSON 记录”的单一稳定 API；`kuna-cli` 是**纯 bin crate**，JSON/token 记录组装就在其中，库嵌入需要自行移植或向上游提补丁。
4. **核心能力可映射，但不是零成本。** 行/ token → 指令地址、xrefs、重命名、注释、类型和函数边界都可通过 JSON 或 `--assert` / `--define-function` 指令获得；这些均在实测中验证。**Kuna 没有可持久化的工程/编辑状态，也没有跨次调用的分析缓存**：用户改名、注释、类型、缓存与增量必须继续由 ReCraft 保存并生成指令传入。Kuna 的内部 IR 不对外暴露，ReCraft 依赖 `recraft-ir` 的 IR/分析能力不能直接沿用。
5. **实测通过 x86、x64、AArch64。** 在 Windows 上分别用 32 位 PE、64 位 PE、AArch64 PE 和 AArch64 ELF 冒烟：均能发现函数并产出 C；`line_mappings`、`tokens` 字段齐全。小文件单函数调用约 130–260 ms，一个 64 KB PE 全量 `decompile-all --json --tokens` 为 4.6 s / 105 个函数 / 5.0 MB JSON（非正式基准）。
6. **推荐：不要直接全量替换。** 先做**旁路对照**（Kuna 作为可选第二后端，原 `recraft-decompile` 保持默认），优先在 AArch64 上试点（ReCraft 的 A64 L2 明确只有 L2-lite，见 `docs/DESIGN.md:261-279`），同时用 x86/x64 语料做质量对照。达到验收门槛后，再考虑按架构切换默认后端；全量替换、删除 `recraft-ir`/`recraft-decompile` 应为最后一步。
7. **治理前提：** 现行 `docs/DESIGN.md` ADR-005 写明“自研 L1 反编译器（LIR→MIR→HIR），不集成外部实现”，§7.5 写明“不引入外部反编译器作依赖；如需对照，仅本地手工比对”（`docs/DESIGN.md:570,384`）。正式接入前需要新 ADR 取代/修订这两条，否则实现会与已定决策冲突。
8. **大致工作量（粗估，非承诺）：** CLI 旁路原型 3–5 人日；加上 UI token 映射、用户编辑指令生成、缓存失效、打包、合规与回归，约 2–4 周；库嵌入额外 1–2 周，并带来持续跟进上游的维护成本；全量替换是数月级，且需要处理 IR/UI/MCP 等依赖面。

## 2. 上游现状

### 2.1 版本与提交

- 仓库：<https://github.com/Noelo-Lab/kuna>。2026-12-27 通过 `git ls-remote --tags/--heads` 和 `git clone --depth 1` 检查：`refs/heads/main` 与 `refs/tags/v1.1025` 都是 `5e8f99d69ea16ba9064c5769cb9459dafd8e8de0`；克隆出的 `HEAD` 提交日期为 2026-12-25，标题 `[AUTOMATED] Read a 32-bit Delphi program under its own calling convention (#2496)`。v1.1025 的 GitHub Release 发布于 2026-12-26。
- `vendor/kuna/README.md:3-30` 记载的提交/日期/标签与该提交一致：`5e8f99d69ea16ba9064c5769cb9459dafd8e8de0`（2026-12-25，release v1.1025）。本地 vendor 只有 `kuna-base`、`kuna-num`、`kuna-sleigh` 的 `src/`、x86 与 AARCH64 规格及编译后的 `.sla`；README 明确“The SLEIGH compiler and the rest of Kuna are not included.”
- 上游是每日发版节奏（`.github/workflows/release.yml` 的说明为 “ONE release a night”），且 workspace 各 crate 的 `version = "0.1.0"`、`publish = false`（`decompiler/Cargo.toml:7-12`）。因此：**不能当 crates.io 语义化版本依赖使用，必须按提交/标签固定，并预期接口和选项会持续变动。**
- 官方 v1.1025 Windows 产物仅有 x86_64：`kuna-v1.1025-windows-x86_64.zip`（35.8 MB，解压后 `kuna.exe` 77.33 MB，规格内嵌）；另有 `kuna-v1.1025-specs.tar.gz`（13.7 MB）等。

### 2.2 目录与关键 crate

`decompiler/` 是独立的 Cargo workspace（`members = ["crates/*", "managed/*"]`，16 个成员；`decompiler/Cargo.toml:3-12`）：

| crate | 作用 | 对 ReCraft 的意义 |
|---|---|---|
| `kuna-base` / `kuna-num` / `kuna-sleigh` | 地址/空间、数值、SLEIGH 解码运行时 | ReCraft 已 vendor 这三个 |
| `kuna-decomp` | 反编译核心：phase 分组 P0–P9、IR、结构恢复、C 打印、provenance | 真正要用的反编译引擎 |
| `kuna-analysis` | 程序准备层：ELF/Mach-O/PE/COFF `LoadImage`、字符串、DWARF、PDB、demangle、FID/FLIRT 等 | 若要加载 PE/ELF 并做全程序分析，通常需要 |
| `kuna-console` | `ConsoleProgram`、启动/分析引导、单函数驱动、项目导出核心 | 库嵌入的高层入口之一，也是 `decomp_dbg` 基础 |
| `kuna-cli` | `kuna` 可执行文件：`decompile`、`decompile-all`、`decompile-project`、`xrefs`、`functions` 等 | CLI 接入直接使用；**没有 lib target** |
| `kuna-slacomp` / `kuna-ghidra` / `kuna-wasm` | SLEIGH 编译器、Ghidra 插件后端、wasm 前端 | 按需，不必全部引入 |
| `managed/kuna-jvm` / `kuna-dex` / `kuna-managed` | JVM/Dex 等托管输入 | `kuna-cli` 默认 feature `jvm` 会带入；原生 PE/ELF 接入可关闭 |

依赖规模（`cargo metadata` 于上游提交，按 `x86_64-pc-windows-msvc` 目标、排除 dev 依赖）：

| 入口 | 依赖闭包（含 workspace 成员） | 第三方包 | 其中 ReCraft 当前 lock 没有的名字 |
|---|---|---|---|
| `kuna-decomp` | 33 | 29 | 0 |
| `kuna-analysis` | 57 | 52 | 7 |
| `kuna-console` | 58 | 52 | 7 |
| `kuna-cli` | 86 | 75 | 7 |

7 个新名字：`flirt-sig 0.2.1`、`nonmax 0.5.5`、`pdb 0.8.0`、`ruzstd 0.9.1`、`scroll 0.11.0`、`twox-hash 2.1.5`、`undname 2.1.2`。`kuna-console` 闭包的 52 个第三方包中，有 26 个上游 lock 版本与 ReCraft lock 不同（如 `object 0.39.1` 对 0.40.0、`gimli 0.33.0` 对 0.34.1）；整合时会出现升级、降级或双版本并存，需要统一 `Cargo.lock` 后再测。

### 2.3 许可证与来源

- 根 `LICENSE` 是 Apache License 2.0；`decompiler/Cargo.toml:11` 的 workspace 许可证为 `Apache-2.0`，所有 workspace 成员继承。`NOTICE` 保留 Ghidra、Android JNI 声明、BSim 权重、CRT 名称表等归属；若只 vendor 引擎/规格，至少要保留与之相关的部分。
- 上游 `README.md:27-40` 声明单二进制、Linux/macOS/Windows 支持；其 Ghidra 集成、CLI、wasm 都建立在同一 workspace 上。
- **注意区分：** 上游 Kuna 是 Apache-2.0，本身不附带 AGPL 义务；AGPL-3.0-only 义务来自 ReCraft 整体分发（包括网络服务场景）。把 Apache-2.0 的 Kuna 文件并入后，组合作品可按 AGPL-3.0-only 分发，但 Apache 文件仍应保留 Apache-2.0 声明/许可证/修改说明，不能把上游文件改标为 AGPL-only。

## 3. 调用形态：CLI 子进程 vs Rust 库

### 3.1 CLI（推荐先走）

`kuna` 的命令表见 `decompiler/crates/kuna-cli/src/main.rs:57-81`。与本次相关：

- `kuna decompile <binary> <name|0xaddr> --addr --json [--tokens] [--assert ...] [--define-function ...]`：单函数，JSON 记录形状与 `decompile-all` 相同。**纯文本输出走 `decomp_dbg` 子进程；`--json` 走进程内加载**（`kuna-cli/src/decompile.rs:987-989,1216-1253`）——ReCraft 应使用 `--json`。
- `kuna decompile-all <binary> --json [--tokens] [--functions ...|--addr ...] [--jobs N]`：一次加载、多函数，适合批量与缓存预热。
- `kuna functions <binary> --json`：函数清单（名称、地址、大小、别名、object location 等）；`kuna xrefs <binary> --to|--from ... --json`：交叉引用（含数据引用和 coverage）。
- `kuna decompile-project <binary> ...`：导出 `.c`、`.h`、`.asm`、`README.md`；`--layout per-function` 写 `funcs/<window>/<addr>.c` 与 `index.jsonl`；`--stream` 可在生成过程中读取（`docs/cli.md:5017-5060`）。这不是持久工程文件，只是结果文件。
- `kuna decompile-graph <binary> ...`：整程序 JSON 图，节点含签名、参数、C 体、汇编及调用边（`docs/cli.md:5512-5546`）；可作为全程序 xref/结构的对照输入。
- `kuna disassemble`、`kuna raw-pcode`、`kuna strings` 等：辅助验证或给 ReCraft 的自有分析层补证据。

**JSON 记录关键字段**（`docs/cli.md:2620-2637,2654-2709,2864-2922`；实现见 `kuna-cli/src/decompile_all.rs`）：

```
{binary, count, functions:[{name,address,address_hex,aliases,object_location,size,code,error,
  unstructured_gotos,warnings:[{kind,message,line,address}],
  ranges:[{start,start_hex,end,end_hex}],
  line_mappings:[{line_number,addresses}],
  variables:[{name,type,kind,arg_index,stack_offset,size,line_numbers,addresses}],
  types:[{name,definition,size}], stack_objects:[...],
  tokens:[{text,kind,address,function,variable,global,decl,type}], tokens_error}]}
```

`tokens[].text` 顺序拼接严格等于 `code`；`kind` 取 `keyword/type/function/variable/parameter/global/field/constant/string/comment/label/operator/punctuation/whitespace/newline`。`address` 是该 token 对应的指令地址（注释/标签为其附着地址），`function` 是调用目标入口，`variable` 是 `variables` 数组下标，`global` 是全局数据地址。`line_mappings` 是 1 起始行号 → 排序去重后的指令 VMA。数据由打印器 markup 对照活 p-code IR 解析，不是从 C 文本反推（`docs/cli.md:2697-2709,2911-2915`）。

优点：不改 ReCraft 依赖图、进程隔离、容易 A/B 和回退、可让用户自装或按需下载。缺点：每次调用都重新加载/分析二进制；用户状态必须通过命令行/指令文件传入；Windows 上要管理子进程生命周期和超时；若随 ReCraft 分发，安装包增加约 36 MB（压缩后）。

### 3.2 Rust 库嵌入

可行的证据：

- `kuna-decomp`、`kuna-analysis`、`kuna-console` 均是 lib crate（`decompiler/crates/*/Cargo.toml`）。`kuna-decomp` 暴露 `print_c`、`print_c_with_provenance`、`print_c_with_srcmap`、`extract_variables`、`VarInfo`、`LineMapping`、`CodeProvenance` 等（`kuna-decomp/src/infra/decompile_drive.rs:3452-3497,3650-3677,3850-3868`）。
- `kuna-console` 公开 `bootstrap_from_object`（`src/engine.rs:6218-6224`）、`ConsoleProgram`、`project::decompile_targets`/`decompile_entry`/`FuncResult`（`src/project.rs:62,319,343,582`）；`kuna-console/src/lib.rs` 公开 `engine`、`project`、`assertions` 等模块。
- `kuna-cli` **没有 `src/lib.rs`**，只有 `[[bin]] name = "kuna"`（`kuna-cli/Cargo.toml:48-50`）。`decompile_all` 中的 JSON/token 记录组装、`--assert` 解析与 worker 调度都在这个 bin crate 里；要用同样的输出，需要把这部分逻辑移植进 ReCraft 的适配 crate，或向上游提一个“库化 JSON API”的补丁。
- 构建脚本依赖 crate 之外的仓库内容：`kuna-decomp/build.rs` 读 `phases.toml` 与 `phases.d/` 生成 Rust；`kuna-cli/build.rs` 的 `embed-specs` 递归读取仓库 `specs/` 并 `include_bytes!`。因此 vendoring 不是只拷 `src/`；还要带构建输入，并保证 `.sla` 已生成。上游 git 中**不含 `.sla`**（克隆出的 `specs/` 下 `.sla` 文件数为 0；`make specs` 用 `kuna-slacomp -a specs` 生成，见 `Makefile:39-46`）。ReCraft 现有 x86/x86-64/AArch64 的 `.sla` 由同一版本生成，理论上可复用，但库路径下如何满足 Kuna 的规格根目录/嵌入逻辑**未实测**。

因此：**库嵌入在技术上可行，但不是现成的一行依赖**。它还需要解决规格编译/嵌入步骤、复用 `kuna-cli` 的 JSON/token 组装，以及将 ReCraft 的用户编辑与符号/类型/边界转成 Kuna 可接受的输入。

### 3.3 对比

| 维度 | CLI 子进程（`--json --tokens`） | Rust 库嵌入 |
|---|---|---|
| 接入成本 | 低：调用 + JSON 解析 + 适配层 | 中高：vendoring 依赖、移植记录组装、规格构建 |
| 版本固定 | 固定发布包/二进制（可校验 SHA-256） | 固定提交 + 自行维护 fork/补丁 |
| 状态/编辑 | 每次通过 `--assert`/`--define-function` 传入 | 可持有 `Architecture`/`ConsoleProgram`，但接口不稳定 |
| 进程开销 | 每次加载/分析；可用批量调用摊薄 | 加载一次、多函数；适合交互式单函数重算 |
| 构建与安装体积 | 可选外部二进制（77 MB 解压）；可不进默认安装包 | 进入主二进制，依赖与编译时间并入 ReCraft |
| 与现有 `DecodedInsn`/p-code 复用 | 不能；Kuna 自行解码 | 同样不能直接喂入；仍由 Kuna 解码 |
| 故障隔离 | 子进程崩溃不影响 ReCraft | 需处理 panic/内存/超时 |
| 推荐时机 | **第一阶段** | CLI 试验证明价值后，再决定是否投入 |

## 4. 最小实测

环境：Windows，ReCraft 工作区 Rust/Cargo 1.101.0；Kuna 官方 v1.1025 Windows x86_64 发布包（`kuna.exe` SHA-256 `0d3c81a9f569c1226c33b650241fd7a72eba8c3f6a26e56721e8db0a2e1952db`；zip SHA-256 `9155a4844bc3e989119acc3c864064402062908fdeb16936fe192aacb6ecd69f`）。所有输出写在系统临时目录，未写入仓库。

| 输入 | 架构/格式 | 命令与结果 |
|---|---|---|
| `tests/fixtures/aarch64/tiny-arm64.exe`（1,536 B） | AArch64 PE | `functions --json` 得 8 个函数；`decompile 0x140001000 --addr --json --tokens` 退出 0，约 159 ms；8 行 C、`line_mappings` 3 条、76 个 token、3 个变量、`error:null`；函数体为参数相加后返回 |
| `tests/fixtures/aarch64/tiny.elf`（6,016 B） | AArch64 ELF | `functions --json` 得 32 个函数；`fixture_00` 反编译为 `return a0 + 1;`，22 个 token、1 条映射 |
| `C:\Windows\System32\where.exe`（65,536 B） | x64 PE | `functions --json` 得 204 个入口；`decompile 0x140001010 --addr --json --tokens` 退出 0，约 226–259 ms；34 行 C、20 条映射、352 个 token、3 个变量、1 条 warning；`xrefs --to 0x140001010 --json` 退出 0，返回 `xrefs`/`data_refs`/`coverage` |
| `C:\Windows\SysWOW64\winver.exe`（10 KB 级） | x86 PE | `functions --json` 得 62 个入口；`decompile 0x401430 --addr --json --tokens` 退出 0，约 195 ms；39 行 C、26 条映射、361 个 token、13 个变量、1 条 warning |
| 同上 `where.exe` | x64 PE 批量 | `decompile-all --json --tokens --max-fn-seconds 30`：退出 0，4.64 s，105/105 个函数 `error:null`，69 个带 warnings，0 个 `tokens_error`，JSON 5.04 MB |

补充验证：

- `--assert 'name v1 renamedCounter' --assert 'comment 0x140001010 first-line note'` 生效（改名写入声明、注释出现在对应地址的 C 行）；`--define-function 0x140001000-0x14000100c=renamedByDefine` 能把函数改名为 `renamedByDefine`。
- `--assert 'prototype 0x140001000 long long renamedAdd(long long left, long long right)'` 只改签名/参数名，**不改函数名**；上游文档也明确 “a prototype does not rename the function (`name` renames a local)”（`docs/cli.md:1149`）。另外一条 `name v1 tmpbuf` 在该次调用被拒绝并打印 warning，因为改签名后局部名不再是 `v1`。这展示了用户改名跨调用/跨配置时的脆弱点。
- `kuna.exe --version` 输出 `1.1025`。
- 计时均为本机冒烟、系统缓存已热、小文件，不构成性能结论；每个函数仍进行一次进程启动并重新加载/分析整个二进制。

## 5. 与 ReCraft 现有能力的映射

ReCraft 的硬性要求是“每个 token/行可回溯到指令地址；UI 双向高亮；交叉引用；重命名/注释；缓存/增量；不崩溃、不静默丢指令”（`docs/DESIGN.md:334,355-357,375`）。Kuna 的对应情况：

| ReCraft 能力/数据 | Kuna 提供什么 | 证据 | 接入需补什么 |
|---|---|---|---|
| 每 token/行 → 指令地址 | `line_mappings[].addresses`；`tokens[].address`、`function`、`global`、`variable` | `docs/cli.md:2620-2627,2697-2709,2864-2922`；实测映射字段存在且地址与反编译指令同域，逐行覆盖率仍需在语料上验证 | 把 Kuna 的 token 流映射到 ReCraft 的渲染模型；处理一行多地址、声明行无地址、注释/标签地址与 `PseudoLine.addr` 语义差异；代价是 token JSON 约 4.3 倍大，官方称约多 5% CPU |
| 交叉引用/符号/调用目标 | `kuna xrefs --json`；token 的 `function`/`global`；`decompile-graph` 的调用边 | 实测 `xrefs` 退出 0；`docs/cli.md:3447,5512-5546` | ReCraft 已有 xref 库。可继续以 ReCraft 的 xref 为主，只把 Kuna 结果用于对照或补充；若改用 Kuna，需做地址/函数清单对齐和缓存失效 |
| 函数/变量/全局重命名、注释、类型、函数边界 | 单次运行的 `--assert`（`name`、`type`、`typedef`、`prototype`、`comment`、`data-name`、`import`、`function` 等）与 `--define-function`、`--boundaries`，都支持 `@FILE` | 表格 `docs/cli.md:786-830`；函数命名 `docs/cli.md:570-600,1149`；实测 | **Kuna 不保存编辑**。ReCraft 的 journal 仍是用户数据唯一来源；每次调用由 ReCraft 生成指令文件。需处理指令被拒绝、版本升级后局部名变化、用户改名与 Kuna 新名字冲突；建议开启 `--assert-strict` 或至少收集所有 warning，避免静默丢失 |
| 缓存/增量/撤销 | CLI 无持久分析缓存或工程保存；`--jobs`、`--stream`、`protoorder` 只是单次运行内的优化；解包缓存仅用于自身分发包 | `docs/cli.md:119-121,5017-5060`；实测每次调用重新加载 | 在 ReCraft 派生数据层增加 Kuna 缓存：键至少含二进制哈希、Kuna 版本、架构/切片、全部相关选项与用户指令集合。由于 Kuna 的输出依赖全程序（callee 原型、caller 信息、全局名字、字符串/PDB/DWARF/FID 分析），**只按函数字节做缓存键不安全**；要么整批重算并更新，要么明确纳入相关上下文。缓存的失效策略和撤销语义都需重新设计 |
| UI 中跳转/高亮/图形 | 无 UI；Ghidra 插件是另一宿主。JSON 提供跳转所需地址；`decompile-project`/`graph` 可给整程序产物 | `README.md:27-40,82-96`；实测 token | ReCraft 自己实现高亮/跳转渲染；将 token 地址映射到指令列表和当前函数。现在的 `PseudoLine.addr`/自研 HIR 结构行规则（`docs/DESIGN.md:355-357`）要替换或并存 |
| `recraft-ir` 的 LIR/MIR/HIR、结构恢复、变量/类型分析、AI 引用 | Kuna 内部有自己的反编译 IR 和阶段模型，但对外输出是 C 文本 / JSON；没有稳定的 IR 交换 API | `decompiler/README.md` 的 crate 表；`kuna-decomp/src/lib.rs:1-60`（模块只是导出 C 打印机等接口，无序列化 IR 契约） | 若全量替换，依赖 `recraft-ir` 的分析、AI、MCP、查询功能需重写或放弃。受影响 crate 至少有 `recraft-analysis`、`recraft-cli`、`recraft-query`、`recraft-ui`（它们依赖 `recraft-ir` 和/或 `recraft-decompile`）。这是“只换输出”与“不再自研”的分水岭 |
| ReCraft 已有的分析结果（导入名、字符串、类型、函数清单、签名） | Kuna 有自己的一整套加载/分析：PE/ELF/Mach-O/COFF、DWARF/PDB、demangler、FID/FLIRT、libc 名等 | `kuna-analysis/src/lib.rs:1-33`；`docs/cli.md` 相关章节 | 两套分析结果不会自动一致。第一版可让 Kuna 独立分析二进制，只做文本/地址对照；若要统一符号和类型，需用 `--assert` 把 ReCraft 的用户数据注入，同时接受自动分析结果的差异 |

补充：Kuna 对 `--tokens` 的实现是从打印器 markup 拿 token；记录中的 `variables`/`types` 用于把 token 的 `variable` 下标与类型关联，`stack_objects`、`ranges`、`warnings` 也可直接供 UI 使用。实测在 `where.exe` 的 105 个函数中 token 生成 0 失败，说明该能力不是偶然可用；但仍需在 ReCraft 语料上验证覆盖率和语义等价。

## 6. 许可与合规评估

- 将 ReCraft 的 `deny.toml` 复制到临时目录，在上游 `decompiler/` 运行 `cargo deny --config <副本> check licenses`：退出 0，最终 `licenses ok`（只对未用到的白名单条目给出 warning）。这覆盖了上游 workspace 的依赖图，包括 `MIT OR Apache-2.0`、`Apache-2.0 WITH LLVM-exception`、`Zlib`、`Unlicense OR MIT`、`0BSD OR MIT OR Apache-2.0` 等；其中 `msvc-demangler` 的 `MIT/NCSA` 与 `r-efi` 的 `MIT OR Apache-2.0 OR LGPL-2.1-or-later` 也已被 ReCraft 现有 `Cargo.lock` 接受（两包都在当前 lock 中）。
- 上游代码/规格均为 Apache-2.0（规格来自 Ghidra 12.1.2，见 `NOTICE`）。ReCraft 现有 `vendor/kuna/README.md` 已采用“文件保持 Apache-2.0、整体按 AGPL-3.0-only 分发”的写法，可延续。
- 若扩大到完整 Kuna：
  - 保留上游根 `LICENSE`、`NOTICE`（或摘录与所 vendor 部分相关的归属）；在 ReCraft `NOTICE.md` 中新增 Kuna 与 Ghidra 归属。
  - 上游文件保留 Apache-2.0 SPDX/版权头；因本地化 vendoring 产生的修改文件要标注改动并保留原声明（Apache-2.0 §4）。
  - 不要把上游 Apache 文件改标成 AGPL-only；组合作品整体仍按 AGPL-3.0-only 分发，AGPL 的网络使用条款由 ReCraft 承担。
  - `cargo-deny` 仍需在合并 lock 后重跑；若上游升级带来新的依赖或版本，许可证复核要重做。
- 结论：**许可证不是否决项**；新增的是合规与维护工作，而不是重新许可上游的权利。以上为工程合规判断，不替代正式法律意见。

## 7. 构建、体积、依赖和版本风险

- **工具链**：上游 `rust-version = "1.90"`、edition 2021（`decompiler/Cargo.toml:7-12`）；ReCraft 的 `rust-toolchain.toml` 是 1.101.0，`Cargo.toml` 要求 `rust-version = "1.90"`，当前兼容。
- **无 C 工具链迹象**：上游 README 称单 Rust 二进制；`Cargo.lock` 中没有 `cc`、`bindgen`、`cmake`、`openssl-sys` 等原生构建包。验过的 `cargo check -p kuna-decomp --locked` 在冷缓存下 **74.2 s 成功**（5 条 warning）；没有做完整 release 链接，也没有构建 Windows/Linux 全平台安装包。
- **依赖面**：`kuna-console` 闭包（Windows 目标）58 个包中 52 个第三方包，只有 7 个是 ReCraft lock 里没有的包名；其余多数 ReCraft 已有，但 26 个版本不一致。对 ReCraft 而言“新增大量 crate”的说法不准确，真正的成本是**版本对齐、重复版本、编译时间与锁文件治理**。`kuna-cli` 默认 `jvm` feature 会带 `kuna-jvm` 等托管 crates；原生接入应使用 `default-features = false` 或不用 `kuna-cli`。
- **规格与体积**：上游仓库无预编译 `.sla`；需要 `make specs`（`kuna-slacomp`）或使用发布包已嵌入的规格。`kuna.exe` 为 77.33 MB（内嵌规格），仅 Windows x86_64 官方产物。若库嵌入 ReCraft，主二进制与构建时间都会增长；可裁剪为 x86/x86-64/AArch64 规格并关闭不需要的功能，但裁剪后的体积/编译时间**未实测**。
- **接口稳定性**：上游每日发版、crate `publish = false`、`0.1.0`，且大量功能靠 CLI/选项演进；CLI 的 JSON 字段虽然文档化并有测试，但长期契约和弃用策略需与上游确认或在 ReCraft 侧做版本适配层。选项名对大小写/分隔符敏感（`docs/cli.md:322-330`）。
- **质量/性能风险**：本次只做了小样本冒烟，未在 ReCraft 的 x86/x64/AArch64 语料（O0/O1/O2、真实程序、反混淆样本）上对比质量；未测大二进制加载时间、内存峰值、并发 worker、超时行为。上游自称 19 MB 二进制 3 分钟内反编译（`README.md:15-17`），但这是上游声明，不是 ReCraft 场景的承诺。
- **可控的缓解**：固定标签/提交与产物 SHA-256；保留自研后端作为默认与回退；`--json` 调用的超时/内存限制；对 `error`、`warnings`、`unstructured_gotos`、`tokens_error` 全部显式处理；建立自己的验收语料和快照。

## 8. 替换或并存的候选方案

| 方案 | 说明 | 优点 | 风险/代价 | 建议 |
|---|---|---|---|---|
| A. 全量替换 | 用 Kuna 输出取代 `recraft-decompile`，删除自研 IR 管线 | 代码少一套维护；立即获得 Kuna 的还原能力 | 用户数据、缓存、token 语义、UI、MCP/AI、A64 L2 等全部要重建；失去自有 IR；需改 ADR-005；上游接口/质量/体积风险集中暴露 | **现在不做**；仅作为远期选项 |
| B. 旁路对照（feature/配置开关） | 默认仍用自研后端；用户可选“用 Kuna 反编译此函数/对照” | 不破坏现有流程；可用同一函数并排比较；失败即回退；最容易量化收益 | 两套命名/类型/地址语义不同，UI 要显示“来源”；缓存要分后端 | **推荐第一步** |
| C. 按架构/函数切换 | 例如 AArch64 走 Kuna，x86/x64 暂留自研；或对低质量/失败函数回退 Kuna | 把 Kuna 用在收益最大的地方（A64 L2-lite）；逐步验证 | 两后端都要维护；切换标准（质量/失败判定）需定义；跨架构 UI 一致性 | **在 B 验证后作为第二阶段** |
| D. 库嵌入替代 CLI | 用 `kuna-console`/`kuna-analysis` 在主进程内重算单函数 | 免进程启动/重复加载；可与编辑状态同进程交互 | 需要 vendoring、规格构建、移植 JSON 组装；依赖/编译时间进主工程；上游 API 变动直接冲击 | 若 B 落地后交互延迟成为瓶颈，再评估 |

`docs/DESIGN.md:570,384` 的 ADR-005 与 §7.5（“不引入外部反编译器作依赖；如需对照，仅本地手工比对”）和上述 B/C/D 均冲突；报告不直接改决策，但建议产品/维护者在 spike 前先确认是否允许把“对照”扩展为“可选依赖”。另外，`docs/DESIGN.md:375` 要求“不能静默丢指令”，而 Kuna 的 `tokens_error`、`warnings`、`unstructured_gotos` 都是需要 ReCraft 侧显式处理的信号。

## 9. 推荐路线、里程碑与验收

总体路线：**固定上游 → CLI 旁路 → 能力适配与语料验证 → 决定是否按架构切换/库嵌入 → 最后才谈全量替换。** 始终保持“原后端可回退”的开关。

| 里程碑 | 内容 | 产出/验收 |
|---|---|---|
| M0 决策与基线（0.5–1 天） | 明确是否修订 ADR-005/§7.5；固定 Kuna `v1.1025`/`5e8f99d`，记录发布包 SHA-256；选定 10–20 个覆盖 x86/x64/AArch64 的函数与 3–5 个整程序样本 | 新 ADR 草案；版本/哈希/回退方案；基线：现有后端的文本、token 地址、耗时、错误数 |
| M1 CLI 旁路原型（3–5 天） | 增加仅开发用的开关/命令：调用 `kuna.exe decompile --json --tokens`（单函数）与 `decompile-all --json`（批量），解析到内部“Kuna 结果”结构；不做默认切换，不改用户数据模型 | 并排显示/导出对照；`error`、`warnings`、`unstructured_gotos`、`tokens_error` 全量上报；超时/崩溃可回退；测试锁定 JSON 字段 |
| M2 ReCraft 适配（1–2 周） | token/line 映射进 UI；ReCraft journal → `--assert @file` / `--define-function @file`；函数边界、用户类型、注释、改名往返；定义缓存键与失效；xref 对齐；AArch64 试点开关 | 见下方验收标准；至少一轮人工审查 diff；对 AArch64 与 x86/x64 分别记录质量与性能 |
| M3 量化决策（2–4 天） | 在语料上对比：结构化率、表达式质量、变量/类型正确性、provenance 覆盖率、错误率、p50/p95 耗时、峰值内存、JSON/二进制体积；评估维护成本 | 书面结论：保持旁路 / 按架构启用 / 继续库嵌入 / 停止；不达标可无痛回退 |
| M4 库嵌入（可选，1–2 周） | 仅在 M2 证明交互延迟或状态传递是瓶颈时；vendor 所需 crate（含构建输入）并实现同一结果接口 | 同一组验收通过；许可证/NOTICE/构建/测试通过；上游升级流程演练 |
| M5 默认切换/全量替换（可选，另行评估） | 逐架构切换默认；最后才考虑删除旧管线 | 至少 1–2 个发布周期的并行验证；完整功能对齐；用户数据迁移方案 |

建议验收标准（需在 M0 与维护者确认具体阈值）：

1. **溯源：** 所有实际生成的指令级 token 都能解析到映射地址；指令行的 `line_mappings` 覆盖率不低于现有后端（当前要求见 `docs/DESIGN.md:355-357,375`）；每行/每条语句的 UI 跳转正确。
2. **编辑往返：** 函数名、局部变量、类型、注释、全局名、函数边界在保存 → 重开 → 重算后保持一致；Kuna 拒绝或忽略指令必须显式报错/回退，不能静默丢失；上游版本变化导致的局部名变化有测试。
3. **不静默降级：** `error`、`tokens_error`、warnings、`unstructured_gotos` 全部映射到 ReCraft 的提示/回退策略；失败函数不破坏现有结果。
4. **质量：** 在 ReCraft 的 x86/x64 语料上不劣于现有 L1/L2 质量门槛；在 AArch64 上明确优于/补齐现有 L2-lite，且无崩溃、无大规模变量/类型退化（以人工审计 + golden diff 计）。
5. **性能/资源：** 单函数与整程序调用在目标机器上达到交互/批处理阈值；内存、并发、超时可控；缓存命中/失效正确。
6. **工程/合规：** Windows 构建通过，`cargo fmt/clippy/test` 与 `cargo-deny` 通过；`NOTICE`/许可证/第三方归属完整；安装包体积增量在可接受范围；版本升级有回滚路径。

## 10. 关键未决问题

1. **产品目标到底是哪一档**：是“用 Kuna 的输出替代现有伪 C 文本”，还是“连 `recraft-ir` 的分析/IR 管线也退役”？前者可以保留大量自研资产，后者代价和风险高一个量级。
2. **质量结论未知**：本次仅验证“能出结果、有溯源字段”，尚未在 ReCraft 语料（尤其 32 位 x86、AArch64 Windows ABI、O2、真实程序与反混淆样本）上比较变量/类型/结构恢复质量。需要 M1/M2 的对照数据才能决定是否切换。
3. **如何维护用户编辑的稳定性**：Kuna 的局部变量名是分析派生的；改名/类型指令可能因签名变化而失效（本次实测已出现 `name v1` 被拒）。需要设计稳定 ID 或更粗粒度的重新绑定策略，以及失败回退。
4. **缓存边界**：哪些全程序分析结果进入缓存键？如何处理 callee 原型、全局符号、用户类型变化导致的批量失效？`--jobs` worker 与进程级缓存对 Windows 内存/启动时间的影响未测。
5. **库嵌入的维护方式**：是否接受维护一个固定提交的 fork/补丁（如把 `kuna-cli` 的 JSON/token 组装提升为库 API）？若接受，版本升级节奏和回归成本要明确。
6. **体积与分发**：把 77 MB 单文件/数十 MB 规格打进 ReCraft，还是让用户单独安装 Kuna 并由 ReCraft 探测 `KUNA_*` 环境变量/路径？后者体积小但版本漂移和“功能不可用”的体验要处理。
7. **函数清单不一致**：本次 `where.exe` 上 `functions --json` 列出 204 个入口，而 `decompile-all --json` 产出 105 条函数记录（可能排除了导入槽/无函数体条目，尚未核实）。接入前必须让“Kuna 的函数集合”与 ReCraft 的函数库/边界模型一一对齐。
8. **ADR 决策**：是否以及如何修订 ADR-005 与 §7.5（允许“可选外部后端对照”还是允许“依赖外部反编译器”）需要维护者明确；这决定 B/C/D 是否合法立项。

## 11. 证据、路径与复现

### 11.1 仓库内证据

- `vendor/kuna/README.md:3-30`：vendor 提交/标签、仅含三个解码 crate 与 x86/AARCH64 规格、本地改动范围。
- `docs/DESIGN.md:261-279`：当前解码与 A64 L2-lite；`:324-385`：三层 IR、每行/每 token 地址、质量门槛与“不引入外部反编译器作依赖”；`:502-509,570,578-584`：AGPL、依赖白名单、ADR-005/010/013/015。
- `docs/X86-KUNA-SPIKE.md`、`docs/SLEIGH.md`：现有 SLEIGH 解码接入的结果与边界；`crates/recraft-decompile/src/lib.rs:1-16,1516-1522`（L0/L1/L2、每行保留 source address、缓存 `VERSION`）；`crates/recraft-core/src/session.rs:55-57`（伪代码缓存 salt）。
- `deny.toml`（allow 白名单，`graph.targets = x86_64-pc-windows-msvc`；`openssl`/`openssl-sys` 禁用）；`rust-toolchain.toml`（1.101.0）；`Cargo.toml:3-13`（edition 2024、rust-version 1.90、AGPL-3.0-only）。
- 依赖面：依赖 `recraft-ir` 的 crate 有 `recraft-analysis`、`recraft-decompile`；依赖 `recraft-decompile` 的有 `recraft-cli`、`recraft-query`、`recraft-ui`（由各 crate 的 `Cargo.toml` 与源码引用核对）。

### 11.2 上游固定链接（提交 `5e8f99d69ea16ba9064c5769cb9459dafd8e8de0`）

- 仓库/提交：<https://github.com/Noelo-Lab/kuna/tree/5e8f99d69ea16ba9064c5769cb9459dafd8e8de0>；Release v1.1025：<https://github.com/Noelo-Lab/kuna/releases/tag/v1.1025>；Windows 包：<https://github.com/Noelo-Lab/kuna/releases/download/v1.1025/kuna-v1.1025-windows-x86_64.zip>。
- <https://github.com/Noelo-Lab/kuna/blob/5e8f99d69ea16ba9064c5769cb9459dafd8e8de0/LICENSE>、`NOTICE`；`decompiler/Cargo.toml#L3-L12`（members、版本、Rust 1.90、Apache-2.0、publish=false）。
- `decompiler/README.md`（crate 表、构建命令）；`decompiler/crates/kuna-cli/Cargo.toml#L33-L50`（features、bin target）；`decompiler/crates/kuna-cli/src/main.rs#L57-L81`（命令表）。
- `decompiler/crates/kuna-cli/src/decompile.rs#L987-L989`、`#L1216-L1253`（纯文本走 `decomp_dbg`，`--json` 走进程内）；`decompiler/crates/kuna-cli/src/decompile_all.rs`（JSON 记录组装）。
- `decompiler/crates/kuna-decomp/src/infra/decompile_drive.rs#L3452-L3497`（`print_c_with_provenance`/`print_c_with_srcmap`）、`#L3850-L3868`（`LineMapping`/`CodeProvenance`）；`decompiler/crates/kuna-console/src/engine.rs#L6218-L6224`（`bootstrap_from_object`）；`decompiler/crates/kuna-console/src/project.rs#L62,L319,L343`（`FuncResult`、`decompile_targets`）。
- `decompiler/crates/kuna-console/src/lib.rs`（公开模块）、`decompiler/crates/kuna-decomp/src/lib.rs#L1-L60`（核心/阶段模块）；`decompiler/crates/kuna-decomp/build.rs#L1-L40`、`decompiler/crates/kuna-cli/build.rs#L1-L11`（构建输入）；`Makefile#L34-L46`（binaries/specs 目标）。
- `docs/cli.md#L267-L320`（`kuna decompile`）、`#L570-L600`（`--define-function`）、`#L786-L830`（`--assert` 指令表）、`#L1149`（prototype 不改函数名）、`#L2620-L2709`（JSON 字段/line_mappings/变量/警告）、`#L2864-L2922`（tokens）、`#L5017-L5060`（project export）、`#L5512-L5546`（decompile-graph）。
- `docs/cli.md#L267-L280`（`decomp_dbg` 子进程与模式）、`#L322-L342`（选项名/值校验）；`docs/cli.md#L119-L121`（仅自身解包缓存）。

### 11.3 本次执行记录

- `git ls-remote --tags/--heads`：`main` 与 `v1.1025` 均指向 `5e8f99d69ea16ba9064c5769cb9459dafd8e8de0`；`git clone --depth 1` 到 `%TEMP%\kuna-upstream-research`（未进入仓库）。
- `cargo metadata --format-version 1 --locked`：16 个 workspace 成员、107 个包；Windows 目标闭包统计如上（不修改上游文件）。
- `cargo check -p kuna-decomp --locked`：退出 0，74.2 s（冷缓存，5 warnings）。
- 将 `deny.toml` 复制到临时目录运行 `cargo deny --config <copy> check licenses`（上游 `decompiler/`）：退出 0，`licenses ok`。
- 从 Release 下载并解压 `kuna-v1.1025-windows-x86_64.zip` 到 `%TEMP%\kuna-release-1.1025`，运行第 4 节所列 `kuna.exe` 命令；输出写到 `%TEMP%`。SHA-256 见第 4 节。
- 约束遵守：只新增本报告文件；未改 `Cargo.toml`/`Cargo.lock`、未提交、未启动发布流程；上游克隆、发布包与所有实验输出均在系统临时目录。
