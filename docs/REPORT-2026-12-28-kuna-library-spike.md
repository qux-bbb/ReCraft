# Kuna 反编译库接入 spike（2026-12-28）

分支：`kuna-decompiler-spike`；结论：**库接入可行，已完成可用的旁路原型**。默认反编译后端
（`recraft-ir` + `recraft-decompile`）未改动，Kuna 只在 `recraft-cli --features kuna` +
`decompile --backend kuna` 时启用。前置调研见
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

## 2. 怎么用

```powershell
# 默认构建（不含 Kuna）
cargo build -p recraft-cli

# 启用 Kuna 实验后端
cargo build -p recraft-cli --features kuna

target\debug\recraft-cli.exe decompile notepad.rcraft --addr main --backend kuna
target\debug\recraft-cli.exe decompile notepad.rcraft --addr 0x140001300 --backend kuna --addresses
target\debug\recraft-cli.exe decompile notepad.rcraft --addr 0x140001300 --backend kuna --json
```

`--backend recraft`（默认）行为与 0.5.0 完全一致。

### 图形界面（实验）

```powershell
cargo build -p recraft-ui --features kuna
target\debug\recraft.exe
```

打开工程后，菜单 **选项 → 切换 Kuna 反编译（实验）** 会把反编译视图切到 Kuna 输出（标题带
`[Kuna]`），再点一次恢复内置后端。该菜单项只在带 `kuna` feature 的 GUI 构建里出现；默认
`cargo build -p recraft-ui` 没有它。Kuna 视图复用现有 `PseudoView` 的行号、语法着色、折叠、
滚动和地址光标，行地址取自 Kuna 的 `line_mappings`（未映射行回退到函数起点）；当前是
**只读实验视图**：在 Kuna 模式下的变量改名/行尾注释命令会被忽略并提示切回内置后端。
每次切换/跳转在当前 UI 线程同步调用 Kuna 库（本机约 0.1–0.3 秒），会短暂阻塞界面。
也可以启动时设置环境变量 `RECRAFT_KUNA_BACKEND=1` 直接以 Kuna 后端打开（同样只在带
`kuna` feature 的构建里生效，供脚本/截图用）。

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

## 4. 验证

- `cargo test --manifest-path crates/recraft-kuna-decomp/Cargo.toml`：AArch64 fixture 的库级
  smoke test 通过（1 passed）。
- `cargo build -p recraft-cli`（无 feature）：通过；`--backend kuna` 返回预期错误。
- `cargo build -p recraft-cli --features kuna`：通过。
- `cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`：
  通过（worktree 新环境缺少未入库的 `corpus/build/x64/corpus.exe` 等夹具时，UI 测试此前失败；
  从主仓库复制这些本机生成文件后全过，不是代码回归）。
- `cargo clippy --manifest-path crates/recraft-kuna-decomp/Cargo.toml --no-deps -- -D warnings`：
  通过。Kuna 自身依赖在编译时有 5 条上游 warning（未改其 `src/`）。
- `cargo test -p recraft-ui --features kuna kuna_backend_toggle_renders_the_kuna_pseudo_c`：通过
  （`Workspace::open` → `jump_to(add_leaf)` → 切 Kuna → 面板出现 `add_leaf` 与
  `return a0 + a1;` → 再切回内置输出）。
- `cargo deny check licenses`：`licenses ok`（Kuna Apache-2.0 与 `deny.toml` 白名单兼容）。

## 5. 已知差距与风险

1. **不是完全等价的驱动**：`kuna-cli` 的驱动默认值里，`errortoomanyinstructions=off` 属于上游
   option database，当前 spike 没移植；只注入了 `listing=on` 与非 x86-64 的
   `funcstart_patterns/aif`。Rust 签名、FID/DWARF 等 CLI 开关也尚未桥接，大函数的超限行为
   可能与 `kuna decompile-all` 不同。
2. **用户数据与编辑**：Kuna 不读取 ReCraft 的改名/注释/类型/原型/自定义函数边界；当前只兜底
   传函数边界与函数名，其余编辑需要后续用 assertions/`declare_function` 注入，并处理 Kuna
   拒绝指令的回退。
3. **GUI 仍是最小实验视图**：只有“切换 Kuna 反编译”开关，没有 ReCraft 的缓存/增量、没有做
   MCP/AI/xref 的 Kuna 适配，也没有按 token 高亮；编辑在 Kuna 模式下是只读的。Kuna 库调用在
   UI 线程同步执行，大函数/慢机器上会卡顿；后续需要后台任务和结果缓存。`--json` 里的 token
   已带地址，但 ReCraft 的渲染模型还没有消费它。
4. **体积与构建**：`vendor/kuna-decompiler` 约 39.8 MB（1992 个文件，主要是 Kuna 源码）；
   `recraft-cli` debug 二进制在启用 feature 后约 59.4 MB（含 6.5 MB 规格），release 体积和
   编译耗时未单独测量。
5. **函数清单一致性**：Kuna 的函数发现与 ReCraft 不同（调研中 `where.exe` 上游 CLI 的
   `functions` 与 `decompile-all` 条目数就不一致）；适配层已用 `declare_function` 兜底，
   但批量对照前仍需统一函数集与边界。
6. **输出差异**：Kuna 使用 `int4`/`int8`/`undefined` 等 Ghidra 风格类型，与 ReCraft 现有
   L2 伪 C 和 golden 完全不同；本 spike 不追求文本兼容。

## 6. 建议的下一步

- 若决定继续：先把 `kuna-cli` 的 driver defaults 完整移植（含上游 option database 的
  `errortoomanyinstructions`），再用 ReCraft 语料做结构化率/覆盖率/耗时/错误率的并排对照。
- 设计 ReCraft journal → Kuna assertions 的稳定映射（改名、类型、注释、边界），以及 Kuna
  输出 → ReCraft 行/token/addr 模型的渲染；在验证前保持 `--backend kuna` 为 opt-in。
- 重新评估 vendoring 形态（CLI 子进程 vs 库）；本 spike 证明库路径可编译、可调用、可拿到
  token/行溯源，但仍需正式 ADR 修订 ADR-005 / DESIGN §7.5 后才能考虑替换默认后端。
