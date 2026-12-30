# Kuna 反编译库接入 spike（2026-12-28）

分支：`kuna-decompiler-spike`；结论：**Kuna 反编译库已接入并成为默认反编译后端（ADR-020）**。
内置 `recraft-ir` + `recraft-decompile` 保留为 `--backend recraft` 与
`--no-default-features` 回退。前置调研见
[REPORT-2026-12-27-kuna-decompiler.md](REPORT-2026-12-27-kuna-decompiler.md)。

## 1. 做了什么

- 新增 `crates/recraft-kuna-decomp`：封装 vendored Kuna 库的一元反编译入口，返回伪 C、行映射、
  token 源映射、warnings、变量数与 proto；在 64 MiB 栈的工作线程中运行（Kuna 的递归阶段在
  Windows 默认 1 MiB 主线程栈上会溢出）。
- 新增 `vendor/kuna-decompiler/`：Noelo-Lab/kuna `v1.1025`（commit `5e8f99d…`，Apache-2.0）
  的**最小反编译子集**：`kuna-decomp`、`kuna-analysis`、`kuna-console`。`kuna-base` /
  `kuna-num` / `kuna-sleigh` 复用已有的 `vendor/kuna`，避免同名包在 ReCraft lockfile 冲突。
  上游的 `kuna-cli`、SLEIGH 编译器、JVM/Dex、harness、测试夹具没有 vendored。
- `recraft-cli` 增加可选 Cargo feature `kuna` 与
  `decompile --backend {recraft|kuna}`（默认 `recraft`）；未启用 feature 时仍可解析 `--backend kuna`，
  但返回明确的“请用 `--features kuna` 构建”错误。默认 `cargo build -p recraft-cli` 不编译
  Kuna 库。
- Kuna 后端输出形态：
  - 文本：Kuna 渲染的伪 C；`--addresses` 每行前缀该行第一个映射地址（未映射行留空）；
  - `--json`：保留 `engine/start/name/gotos/structured/lines`，并附 `line_mappings`、`tokens`
    （token 的 `addr`/`callee`/`variable`/`decl`/`type`）与 `warnings`/`tokens_error`；
  - `--out` 可用；`--structured`/`--l2` 是 ReCraft 后端参数，和 `--backend kuna` 一起使用时明确拒绝。
- ReCraft 项目内保存的是原始镜像字节：Kuna 后端先把 `.rcraft` 的镜像分块写到临时文件，再交给
  Kuna 的 loader；地址仍用 ReCraft 项目里解析出的函数起点。Kuna 自己的函数发现与 ReCraft 不同，
  当它找不到该地址时，适配层用 ReCraft 的函数起止和名字调用 Kuna 的 `declare_function`
  （等价于上游 `--define-function`）兜底。
- 规格：`recraft-kuna-decomp` 的 build.rs 把 `vendor/kuna/specs` 的 x86 与 AArch64 规格
  （6.5 MB）嵌入二进制，首次调用时落到临时目录；不需要用户设置 `KUNA_SPECS`。
- **ReCraft 数据注入**：`recraft-kuna-decomp::session_directives` 从 Session 生成 Kuna
  assertion：所有函数的边界与名字（`function`）、用户原型（`prototype`）、用户结构体
  （`typedef`，按字节偏移补 `pad_*` 字段保留布局）、用户注释（`comment`），以及全局/字符串/IAT
  名字（`data-name`；`MODULE.dll!Api` 形式改发 `import <slot> Api`）。适配层在分析 commit
  之后调用 `apply_program_scoped`，并在结果 `injection.{requested,applied,rejected}` 中报告
  每条指令的去向；被拒绝的指令带原因，不会静默丢失。
- **局部/参数注入**：`session_local_hints` 读取 ReCraft 的 `apply-type` 绑定和栈变量改名。
  适配层先解一次，用 Kuna 产出的 `variables` 找到对应参数/栈变量，再追加 symbol-scoped
  `type`/`name` 指令让 Kuna 自动做第二遍；参数名取自打印签名的标识符（`param_1` 实际打印为
  `a0`），因为 Kuna 的 `VarInfo.name` 是内部名。`field_probe` 现在输出
  `uint4 field_probe(Probe *a0) { … return a0[2].count; }`。
- **driver defaults**：按 `kuna-cli` 的 `driver_default_options_for_arch` 注入
  `errortoomanyinstructions=off`、`listing=on`（非 x86-64 另加 `funcstart_patterns/aif`）；
  `errortoomanyinstructions` 走上游 option database，其余走 Kuna 命名选项。分析 commit 后还
  调用 `kuna_callwide::prepare`。
- **GUI 后台化与缓存**：`jump_to` 把 Kuna 库调用放到后台线程，先显示
  `Kuna 正在反编译…`；Shell 每帧调用 `poll_kuna` 收结果并刷新。Kuna 结果按 anchor 缓存，
  编辑/分析/切换后端时失效。首次打开工程、`reload` 以及镜像读取/directive 准备仍在 UI 线程。

## 2. 怎么用

```powershell
# 默认构建：包含 Kuna，且默认使用它
cargo build -p recraft-cli

# 仅内置后端（不含 Kuna）
cargo build -p recraft-cli --no-default-features

# 默认即 Kuna；--backend recraft 显式回退
target\debug\recraft-cli.exe decompile notepad.rcraft --addr main
target\debug\recraft-cli.exe decompile notepad.rcraft --addr main --json
target\debug\recraft-cli.exe decompile notepad.rcraft --addr main --backend recraft --l2
```

`--backend recraft` 行为与 0.5.0 的内置后端一致。
`--structured` / `--l2` 是内置后端的层级渲染器：不写 `--backend` 时自动选内置后端，以保持
旧脚本和 demo 的兼容；显式 `--backend kuna` 与它们同用仍会报错。

### 图形界面（实验）

```powershell
cargo build -p recraft-ui
target\debug\recraft.exe
```

默认构建启用 `kuna` feature，打开工程即走 Kuna 后端（标题带 `[Kuna]`）；菜单
**选项 → 切换反编译后端（Kuna / 内置）** 可在两者间切换。`cargo build -p recraft-ui
--no-default-features` 不包含 Kuna。Kuna 视图复用现有 `PseudoView` 的行号、语法着色、折叠、
滚动和地址光标，行地址取自 Kuna 的 `line_mappings`（未映射行回退到函数起点）；当前是
**可编辑视图**（2026-12-30 起，见 [编辑写回报告](REPORT-2026-12-30-kuna-edit-writeback.md)）：
在 Kuna 模式下，有唯一 ReCraft 绑定的变量可改名、行尾注释可编辑；未绑定或不唯一的变量会
给出提示而不是写库。类型/签名编辑仍未做。
`jump_to`、打开工程和 reload 的 Kuna 调用已放到后台线程并显示占位，结果按 anchor 缓存；
镜像读取/directive 准备仍在 UI 线程。可用 `RECRAFT_BACKEND=recraft`（或
`RECRAFT_KUNA_BACKEND=0`）在带 Kuna 的构建里启动内置后端。

![Kuna 后端在反编译视图中的实验视图](images/kuna-gui-spike.png)

## 3. 实测

环境：Windows，worktree 的 debug 构建；测试样本是主仓库已有的语料/系统 DLL 和仓库内
`tests/fixtures/aarch64/tiny.elf`。时间是整个 CLI 进程（含打开项目、写临时镜像、Kuna 加载与
分析），单次测量、仅作量级参考。

| 样本 | Kuna 结果 | 备注 |
|---|---|---|
| `tiny.elf` AArch64 `0x1000` | `int8 fixture_00(int8 a0) { return a0 + 1; }` | 1 行映射、13 token；`--json` 的 token `addr` 可见 `0x1000` / `0x1004` |
| `corpus.exe` x64 `0x140001040` (`add_leaf`) | `int4 add_leaf(int4 a0,int4 a1) { return a0 + a1; }` | Kuna 的 Ghidra 风格类型名与 ReCraft 不同 |
| `where.exe` x64 `0x140001010` | 反编译成功，21 行映射、217 token | `tokens_error=null`；`--addresses` 中 `0x140001010` 等行可见 |
| `winver.exe` x86 entry `0x401950` | `void sub_401950(void) { sub_401c29(); sub_4016c9(); }` | x86 PE 可反编译 |

`recraft-cli decompile ... --backend kuna` 的大致耗时：`where.exe` 230 ms（ReCraft 111 ms）、
`corpus.exe` 143 ms（ReCraft 100 ms）、`tiny.elf` 109 ms（ReCraft 85 ms）。这是**每次调用都
重新加载并分析整个镜像**的结果，尚未做缓存。

### 注入 ReCraft 数据后的同函数对照

注入后所有对照函数的 directive 均被 Kuna 接受（`rejected=0`）：crackme 596/596、notepad
853/853、where 201/201、tiny.elf 32/32、corpus 31/31。`crackme main` 的 `puts`、`printf`、
`fflush`、`fgets`、`strpbrk`、`strcmp`、`strlen`、`__acrt_iob_func` 现在都能显示为可读名字，
而注入前是 `sub_140004cc4` 等。

| 函数 | ReCraft L2 | Kuna（注入后） |
|---|---:|---:|
| crackme `main` | 60 行 / 0 goto | 37 行 / 0 goto |
| crackme `sub_140004cc4`（puts 包装器） | 141 行 / 0 goto | 75 行 / 0 goto |
| notepad `WinMain` | 180 行 / 4 goto | 89 行 / 0 goto |
| where `sub_140001010` | 46 行 / 0 goto | 35 行 / 0 goto |
| corpus `branchy` | 9 行 / 0 goto | 8 行 / 0 goto |
| tiny.elf `fixture_00` | 4 行 / 0 goto | 4 行 / 0 goto |

`corpus.exe` 的 31 个函数全量对照：ReCraft 合计 488 行、Kuna 393 行；两边都是 0 goto、0 错误。
Kuna 的签名/局部类型也更具体（例如 notepad `WinMain` 恢复成
`int4 WinMain(HINSTANCE hInstance,HINSTANCE hPrevInstance,LPWSTR lpCmdLine,int4 nShowCmd)`，
局部出现 `MSG`、`GUID`、`REGHANDLE` 等）。这些是“行数/结构/类型”的粗略指标，不等于语义
正确率；复杂样本上的最终判断仍要看人工审查和错误/回退统计。

完整/大样本对照（注入后；notepad 与 crackme 为全部函数，其余按项目全量；Go 取前 30 个）：

| 项目 | 函数 | ReCraft 行 / goto | Kuna 行 / goto | Kuna 错误 |
|---|---:|---:|---:|---:|
| notepad | 518 | 36,751 / 258 | 21,182 / 0 | 0 |
| crackme | 518 | 26,231 / 295 | 17,250 / 0 | 0 |
| where | 104 | 7,277 / 46 | 4,534 / 0 | 0 |
| ELF64 | 53 | 386 / 2 | 315 / 0 | 0 |
| ELF32 | 57 | 526 / 2 | 360 / 0 | 0 |
| ELF-C++ | 24 | 124 / 0 | 108 / 0 | 0 |
| corpus x64 | 31 | 488 / 0 | 393 / 0 | 0 |
| corpus x86 | 32 | 577 / 0 | 406 / 0 | 0 |
| AArch64 | 32 | 184 / 0 | 152 / 0 | 0 |
| Go（前 30） | 30 | 322 / 0 | 230 / 0 | 0 |

全部 Kuna 函数错误为 0；ReCraft 在这些样本上还有 603 处 goto 回退，Kuna 为 0。ELF 家族每个
函数有 1 条 `data-name` 被拒（共 53/24/57 条；例如 ReCraft 名字表里的 `register_tm_clones`
在 ReCraft 函数表里没有、但 Kuna 已把它当函数发现），属于符号归属碰撞，不影响反编译结果，
在 `injection.rejected` 里可见。
## 4. 验证

- `cargo test --manifest-path crates/recraft-kuna-decomp/Cargo.toml`：AArch64 fixture 的库级
  smoke test 与 directive 注入测试通过（2 passed；另有 `signature_parameter_names` 单测）。
- `cargo build -p recraft-cli`（无 feature）：通过；`--backend kuna` 返回预期错误。
- `cargo build -p recraft-cli --features kuna`：通过。
- `cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`：
  通过（worktree 新环境缺少未入库的 `corpus/build/x64/corpus.exe` 等夹具时，UI 测试此前失败；
  从主仓库复制这些本机生成文件后全过，不是代码回归）。
- `cargo clippy --manifest-path crates/recraft-kuna-decomp/Cargo.toml --no-deps -- -D warnings`：
  通过。Kuna 自身依赖在编译时有 5 条上游 warning（未改其 `src/`）。
- `cargo test -p recraft-ui --features kuna kuna`：3 个测试通过（菜单出现开关、切换后端后的
  面板内容、`jump_to` 后台化后结果异步落盘并刷新）。
- `cargo deny check licenses`：`licenses ok`（Kuna Apache-2.0 与 `deny.toml` 白名单兼容）。

## 5. 已知差距与风险

1. **驱动仍有未桥接项**：主要 driver defaults 已按 `kuna-cli` 移植（含
   `errortoomanyinstructions=off`、`listing`、x86-64 以外的发现选项）；Rust 签名、FID/DWARF
   等可选 CLI 开关尚未桥接，无用户指令时与 `kuna decompile-all` 的差异需要继续逐项对照。
2. **用户数据与编辑**：函数名/边界、全局与导入名、用户原型、注释、用户结构体 typedef、
   `apply-type` 结构体参数绑定已注入（后者经 Kuna 的 symbol-scoped 第二遍，实测
   `field_probe` → `Probe *a0`）。非栈局部改名按“ReCraft L2 中出现地址 ∩ Kuna 变量引用地址”
   做保守映射（唯一最高分才采用；手工将 crackme `main::v1` 改为 `counter` 后 Kuna 输出
   同步使用 `counter`）；`argN` 形式按参数序号映射。栈变量改名在 2026-12-30 的 S0 中改为
   按内置 L2 行地址与 Kuna 引用地址求重叠（真实 `crackme` 项目已验证 `var_20` → `buffer`）；
   Kuna 视图的变量改名/行尾注释已接通写回 ReCraft journal，做法与剩余限制见
   [编辑写回报告](REPORT-2026-12-30-kuna-edit-writeback.md)。无唯一绑定的 Kuna 变量仍不能
   写回；Kuna 的 `declare_function`/assertions 仍只读取 ReCraft 当时的快照。
3. **GUI 仍是最小视图**：有切换 Kuna / 内置后端的开关、按 anchor 的结果缓存（编辑/分析/切换
   后端时失效）；`jump_to`、打开工程和 `reload` 都已把 Kuna 库调用放到后台线程（先显示
   `Kuna 正在反编译…`，由每帧 `poll_kuna` 收结果并刷新），但镜像读取和 directive 准备仍在
   UI 线程；大样本首次打开时仍可能有短暂卡顿。MCP/AI 的 `get_pseudocode` 工具在带 `kuna`
   feature 的构建中默认 L2 走 Kuna（`engine: auto`，失败回退内置；`engine: recraft`
   可强制内置；L0/L1 仍走内置），xref 等其它工具仍读 ReCraft 数据；按 token 高亮未做。
   编辑写回已支持有绑定的变量与行尾注释（S1，2026-12-30）；类型/签名编辑未做。
   `--json` 里的 token 已带地址，但 ReCraft 的渲染模型还没有消费它。
4. **体积与构建**：`vendor/kuna-decompiler` 约 39.8 MB（1992 个文件，主要是 Kuna 源码）；
   `recraft-cli` debug 二进制在启用 feature 后约 59.4 MB（含 6.5 MB 规格），release 体积和
   编译耗时未单独测量。
5. **函数清单一致性**：Kuna 的函数发现与 ReCraft 不同（调研中 `where.exe` 上游 CLI 的
   `functions` 与 `decompile-all` 条目数就不一致）；适配层已用 `declare_function` 兜底，
   但批量对照前仍需统一函数集与边界。
6. **输出差异**：Kuna 使用 `int4`/`int8`/`undefined` 等 Ghidra 风格类型，与 ReCraft 现有
   L2 伪 C 和 golden 完全不同；本 spike 不追求文本兼容。

## 6. 建议的下一步

- 默认后端已切到 Kuna（ADR-020）；继续在 notepad/crackme/Go/ELF/AArch64 全语料上做人工审查、
  golden/lint 与错误/耗时统计；`--backend recraft` / `--no-default-features` 保留回退。
- 后续再评估 vendoring 形态（固定提交升级流程、是否向上游回馈 API 修正）与是否把
  ReCraft 的 `recraft-ir` 进一步退役；在此之前内置后端继续作为对照与保险。
