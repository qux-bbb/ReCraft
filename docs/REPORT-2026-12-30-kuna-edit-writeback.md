<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# Kuna 视图编辑写回研究

- 日期：2026-12-30
- 状态：S0 与 S1 已实现（2026-12-30，待合并）；S2 未做
- 范围：让 Kuna 伪 C 视图具备与内置后端同级的编辑能力（变量改名、行尾注释），并把
  编辑写回 ReCraft journal；类型/签名编辑只讨论边界，不在第一阶段。
- 相关：[ADR-020](adr/ADR-020-kuna-default-decompiler.md)、
  [Kuna 库接入与默认后端切换](REPORT-2026-12-28-kuna-library-spike.md)

## 1. 结论

**可行，但不能只删除只读开关。** 当前代码按“显示名”把编辑解析成 ReCraft 身份；Kuna
的显示名和内置后端的生成名是两套体系，直接放行会把名字写到错误的目标上。

必须先补三块地基：

1. **显式绑定**：Kuna 变量 → ReCraft 变量身份（栈槽 / `local_var` 的 `original` /
   `argN`）。绑定由适配层在反编译后算出，随 Kuna 结果一起送到 UI。
2. **修好栈偏移映射**：实测内置 `RenameVar { offset: 0x20 }`（`var_20`）**不会**改到 Kuna
   的栈变量 `s`（Kuna `stack_offset = -0x108`）。这是现有的注入缺口，不修就会“改完没反应”。
3. **让伪 C 视图认识 Kuna 代码**：`pseudo.rs` 的本地变量/声明解析只认内置输出风格
   （`int32 main(...) {`、`char *x;`），Kuna 输出是 K&R 风格（`int4 main(...)` 下一行
   `{`、`char *p; // rax`、`uint1 s [256];`），当前解析结果为空，`N`/`V` 根本不会触发。

其中 **注释写回最容易**：现有 `SetComment(Pseudo)` + 注入已验证可用。变量改名里，**参数
和已能唯一映射的非栈局部**可以复用现有注入通道；**堆栈变量需要先修映射**。

建议分两段交付：

- **S0（地基）**：适配层输出变量绑定表；通过地址/行重叠把栈改名和局部改名统一到绑定上；
  补单元测试和覆盖率基线。
- **S1（MVP）**：Kuna 视图允许对“有绑定的变量”改名、允许行尾注释编辑；写回 journal、
  撤销/重做、重新注入、缓存失效全部打通；无绑定变量给出明确提示而不是静默失败。

## 2. 现状链路

### 2.1 内置后端的编辑路径

- 伪 C 视图（`crates/recraft-ui/src/pseudo.rs`）在 `N`、`V`、`/` 时分别发出
  `Command::RenameVariable { addr, from, to }`、`Command::VarName(addr, offset, name)`、
  `Command::Trailing(addr, text)`。
- `Workspace::handle_commands`（`crates/recraft-ui/src/workspace.rs:1513`）在
  `kuna_backend == true` 时把这三类命令直接拦下并写日志“Kuna 视图为只读”。
- 放行后，内置路径按**显示名**反查身份：`from` 先在 `session.var_names(func)` 的值里找
  栈槽，再按 `var_XX` 的十六进制解析；否则在 `session.local_var_names(func)` 的值/键里
  找恢复局部的 `original`（`v1`、`arg1`…）。最后执行 `RenameVar` 或
  `RenameLocalVar`，走 `edit → journal → reload`。
- `PseudoView` 的“可改名变量”来自它自己解析伪 C 文本得到的 `locals`：签名参数
  （`signature_param_names`）和声明块（`local_declarations` / `is_declaration`）。

### 2.2 Kuna 的编辑面与数据丢弃

- Kuna 结果由适配层 `crates/recraft-kuna-decomp/src/lib.rs` 的
  `decompile_image_bytes_with_hints` 返回，包含 `line_mappings`、`tokens`、
  `variable_details`、`injection`、`warnings` 等。
- UI 的 `kuna_finish`（`workspace.rs:3423`）只把 `code` + `line_mappings` 变成
  `(rows, literals, title)`，即 `type PseudoBody = (Vec<(u64, String)>, Vec<(String, Address)>, String)`
  （`workspace.rs:414`）；`variable_details`、`tokens`、`injection.rejected` 全部丢掉。
- Kuna 模式传给 `PseudoView` 的注释映射是空的（避免与已注入 Kuna 代码的注释重复），所以
  `/` 的“编辑前预填”也拿不到已有注释。
- `edit()` 只调用 `reload()` 重算当前函数，不清 `kuna_cache`（其他函数缓存可能过期）；
  `refresh_after_edit()`（撤销/重做走这里）也没有清。

## 3. 实测记录

用一个临时探针（已删除，未提交）在 `crackme.rcraft` 的 `main` 上跑真实项目副本，
先通过 `Session::execute` 写 journal，再走 `session_directives` + `session_local_hints` +
`decompile_image_bytes_with_hints`：

| 写入 ReCraft 的命令 | Kuna 输出观察 | 结论 |
|---|---|---|
| `RenameLocalVar { original: "v1", name: "索引" }` | 声明变成 `int4 索引; // ebx`，所有使用处同步 | 局部改名可用；Unicode 名可用 |
| `RenameLocalVar { original: "arg1", name: "paramcount" }` | 签名变成 `int4 main(int4 paramcount, ...)` | 参数别名经 `arg_index` 生效 |
| `RenameVar { offset: 0x20, name: "buf_20" }`（内置 `var_20`） | **未生效**，仍是 `uint1 s [256]`；注入报告 596/596，没有新增 `name` 被尝试 | 栈偏移体系不一致，现有映射失效 |
| `RenameVar { offset: -264, name: "buf_108" }`（Kuna 的 `stack_offset`） | 变成 `uint1 buf_108 [256]`；597/597 | 用 Kuna 的偏移可以命中 |
| `SetComment { kind: Pseudo, addr: 0x1400010a7, text: "hello trailing" }` | Kuna 输出在 `p = strpbrk...` 前渲染 `/* hello trailing */` | 注释写回可直接复用 |

基线与命名差异（同一个 `main`）：

- 内置 L2：`int32 main(void)`，局部 `v1, v3, v5 … v14`、栈变量 `var_20[0x100]`；
- Kuna：`int4 main(int4 argc,char **argv,char **envp)`，局部 `argc/argv/envp, p, s, stream, v3, v4`；
  `s` 的 `stack_offset = -264`；`variable_details` 里还包含 `local_130`、`local_128`、
  `local_8`、`stack_8` 这类**没有出现在代码里**（`line_numbers`/`addresses` 为空）的帧槽。

用“Kuna 变量引用地址 ∩ 内置 L2 行地址（行文本里出现的 `vN`/`var_XX`/`argN`）”做简单打分：

| Kuna 可见变量 | 内置候选（重叠分） | 结果 |
|---|---|---|
| `s`（栈） | `var_20=5`，其次 `v13=4` | 唯一最高；限定栈变量后更明确 |
| `p` | `v7=2` | 唯一最高 |
| `stream` | `v5=2`，其次 `v6=1`、`var_20=1` | 唯一最高 |
| `v4` | `v1=3` | 唯一最高 |
| `v3` | `v10=4`、`v13=4` | **平局，无法判定** |
| `argc`/`argv`/`envp` | 参数按 `arg_index` → `arg1/arg2/arg3` | 一一对应 |

这个小函数里 8 个可见变量（3 个参数 + 5 个局部/栈）中 7 个能唯一映射、1 个平局。
它说明地址/行重叠足以作为第一版绑定算法的基础，但**不能假设全覆盖**；平局必须放弃，
不能瞎猜。需要更大语料上测覆盖率。

## 4. 关键约束

1. **名字不能当身份**：内置 `main` 没有 `v4`，而 Kuna 的 `v4` 是 `ebx`；Kuna 的 `v3`
   与内置的 `v3` 也不是同一个变量。直接按 `from` 查内置表会改错或无效。
2. **显示名要以最终代码为准**：`VarInfo.name` 是内部名，参数经过签名/ABI 后可能显示为
   `a0` 等另一拼写；注入 `name` 之后名字又会变。需要从最终 `tokens`（`var` 索引 → 文本）
   取 `display_name`，并只保留出现在代码里的变量。
3. **栈偏移两套口径**：内置用类似 `var_20` 的十六进制槽名（适配层看到的
   `stack_renames` 是 `32`），Kuna 用帧相对偏移（`s` 为 `-264`）；现有的 `±offset`
   猜法只能碰巧命中。实测的地址重叠路线（`s` 的地址包含 `0x140001092`、`0x1400010ac`
   等内置 `var_20` 行地址）更可靠。
4. **本地变量解析器对 Kuna 不生效**：`signature_param_names` 要求行尾是 `) {`、
   `local_declarations` 用同一条件找签名、`is_declaration` 只接受“类型 名称;”两段式；
   Kuna 的 `char *p;`、`uint1 s [256];` 和独立 `{` 行都不满足 → `locals` 为空。`N`/`V`
   因此不可用，声明折叠也不会出现。
5. **名称校验沿用 ReCraft 规则**：`validate_var_name` 拒绝 `arg*`、`var_*`、`sub_*`、
   `loc_*`、`v<数字>` 等“像生成符号”的名字；Unicode 名称允许且 Kuna 实测能渲染。写回
   被拒时要把原因显示给用户（现有 `edit()` 已有“命令失败”日志，但需要确认 UI 反馈）。
6. **缓存要失效**：一次编辑会影响当前函数以外的缓存（函数名/结构体/原型会改变别处输出）；
   至少要清 `kuna_cache`，或者按 `data_version` 给缓存打版本。
7. **注入失败要可见**：当前 `kuna_finish` 丢掉 `injection.rejected`。写回重编译后如果名字
   没生效，应在状态栏/Output 里提示，而不是让用户看到“改完弹回原名”。

## 5. 建议方案

### 5.1 S0：绑定表（适配层）

在 `KunaVariable`（或新增结构）上补最终显示名，并给每个可见变量一个 ReCraft 引用：

```rust
pub struct KunaSymbol {
    pub variable: usize,              // variable_details 的下标
    pub display_name: String,         // 最终 tokens 里的拼写
    pub kind: KunaVarKind,            // Param / Stack / Register
    pub arg_index: Option<usize>,
    pub stack_offset: Option<i64>,
    pub addresses: Vec<u64>,
    pub recraft: Option<ReCraftVarRef>,
}

pub enum ReCraftVarRef {
    Stack { offset: i64 },            // RenameVar
    Local { original: String },       // RenameLocalVar（v1 / arg1 / …）
}
```

解析规则（第一版）：

- 参数：按 `arg_index` → `Local { original: "arg{slot+1}" }`；已有 `argN` 注入通道
  （`local_aliases` 里的 `arg` 前缀 → `arg_index`）可直接复用。
- 栈变量：先看 ReCraft `var_names`/内置 `var_XX` 行；以“该栈变量出现的行地址集合”与
  “内置对应栈变量（未改名时是 `var_XX`/`var_nXX`，已改名时是用户别名）的行地址集合”
  求重叠，唯一最高分才绑定。保留精确偏移/取负作为没有地址信息时的回退。
- 寄存器局部：只在 ReCraft **非栈**局部（`vN`）里按同样的行地址重叠打分；唯一最高分
  才绑定；平局/零分 → `None`。
- 只为 `line_numbers`/`tokens` 非空的可见变量产出绑定。

同时把现有两类 hint 改为按绑定定向：

- `stack_renames`：`(offset, name)` 先按上面的地址法定位 Kuna 变量，再用
  `name <printed> <name>`；不能只比 `stack_offset == ±offset`。
- `local_aliases`：保留现有地址重叠 + `argN` 规则，但产出绑定后复用同一套匹配结果。

这里需要的“内置 L2 变量行地址表”可以在 `session_local_hints` 里构造（适配层已经会调用
`recraft_decompile::pseudocode_l2` 来算局部改名地址）；要考虑把伪 C 局部名解析从 UI
抽到共享位置，避免 UI 和适配层各写一份。

**验收**：对样本函数断言确定的绑定（如 `s → Stack { offset: 0x20 }`、
`v4 → Local { original: "v1" }`、`argc → Local { original: "arg1" }`），并允许
`v3 → None`；全语料注入报告不退化。

### 5.2 S1：UI 写回闭环

1. **扩展 Kuna 结果载体**：`PseudoBody` 改成结构体（或新增并行结构），包含
   `rows`、`literals`、`title`、`symbols`；`kuna_finish` 在工作线程返回它，`poll_kuna`
   存入 `kuna_cache` 并交给视图。中文/英文错误占位和 title 格式保持不变。
2. **`PseudoView` 接受显式局部表**：Kuna 模式直接用 `symbols[*].display_name` 作为
   `locals`（不再依赖文本解析）；同时让 `local_declarations` 认识 Kuna 的 K&R 风格，
   恢复声明折叠。内置后端继续走现有文本解析。
3. **放行与路由**：`handle_commands` 在 Kuna 模式不再整体拦截：
   - `RenameVariable { from, to }`：按当前函数的 `symbols` 找 `display_name == from`；
     唯一命中且 `recraft` 为 `Some` → 发 `RenameVar`/`RenameLocalVar`；未命中或
     `recraft` 为 `None` → 写一条明确的状态日志（不执行任何写操作）。
   - `Trailing(addr, text)`：直接 `SetComment { kind: Pseudo }`。
   - `VarName`：Kuna 代码没有 `var_XX` 记号，保持不适用（可继续拦下）。
4. **注释预填**：Kuna 仍把 Pseudo 注释注入代码显示；另把当前函数的 Pseudo 注释表作为
   “只读预填表”交给 `PseudoView`（不合并进 rows，避免重复），供 `/` 重新打开时预填。
   如果内置时期存的注释地址与 Kuna 行首地址对不上，预填可能为空——可接受，或后续按
   行映射归一化。
5. **缓存失效**：`edit`、`undo`、`redo` 成功路径清 `kuna_cache`（或带 `data_version`
   的缓存键）；Kuna 模式切换/结构体变更同样覆盖。
6. **失败反馈**：重编译后若注入的 `name`/`type` 没生效（`injection.rejected` 或最终显示名
   不等于目标名），在 Output 里给出警告；不要让编辑静默丢失。

**验收（建议新增测试）**：

- 适配层：绑定单测（上面的样本映射）；栈改名经地址映射生效；已有的 `v1→counter`、
  `arg1→paramcount` 不退化。
- UI 单元/集成：Kuna 模式下对可见的栈变量、局部、参数各改名一次 → journal 有记录、
  Kuna 输出使用新名字、撤销后恢复；`/` 注释可添加/修改/删除并随撤销恢复；无绑定变量
  给出提示且 journal 不变；编辑后切换后端，内置视图中的对应名字/注释可见；缓存不会
  返回旧名字。
- 回归：`cargo test -p recraft-ui`、全语料注入对照（0 错误不变）与一次人工抽查。

### 5.3 S2：覆盖率与后续

- 先在 notepad/crackme/Go/ELF/AArch64 全量上测“可见变量中唯一绑定的比例”和平局率；
  如果无绑定变量比例高，再考虑改进打分（类型/寄存器注释/操作数对齐）或给无法映射的
  Kuna 变量加“Kuna 原生改名”存储。
- Kuna 原生改名建议不要复用 `local_var` 的 `vN` 键（会污染内置后端的同名变量），而是
  新表/新命令，按“种类 + arg/stack 或地址指纹”保存，并在每次注入时用同一匹配算法解析；
  需要先测 Kuna 默认命名的跨运行稳定性，风险是上游升级或其它编辑导致偏移。
- 类型/签名编辑不属于本阶段：当前伪 C 面板本来也没有类型编辑，类型入口在结构体面板、
  `apply-type` 和原型编辑（这些已经通过断言进入 Kuna）。之后若要在 Kuna 视图改参数类型/
  结构体，再把 `ApplyType`/`SetPrototype` 接到绑定上即可，属于独立设计。

## 6. 工作量（粗估）

- S0：约 1–2 天（绑定算法 + 栈映射修复 + 单测 + 语料测覆盖率）。
- S1：约 2–4 天（结果载体、解析器适配、写回路由、缓存、UI 测试）。
- S2：视覆盖率结果再定，约 3–5 天（原生改名 / 类型签名 / 全量回归）。

## 7. 建议

先做 S0，并用它修掉已确认的栈变量改名缺口；再在 S0 的绑定表上做 S1 的 MVP。不要先
删掉研究开始时 `workspace.rs` 的只读开关——那会把 `N` 改名写到错误的内置变量或直接无效，
反而比只读更难排查。

## 8. 实施结果（S0 + S1，2026-12-30）

S0 与 S1 已落地，产品代码改动在 `crates/recraft-kuna-decomp/src/lib.rs`、
`crates/recraft-ui/src/workspace.rs`、`crates/recraft-ui/src/pseudo.rs`、
`crates/recraft-cli/src/main.rs`。

**适配层（S0）**

- 新增 `ReCraftVarRef`、`KunaSymbol`、`KunaReCraftVar`；`KunaDecompiledFunction.symbols`
  返回可见 Kuna 变量及其保守绑定。`session_local_hints` 从内置 L2 声明/用户别名构造
  `recraft_vars`（身份、显示名、`rename_to`、行地址）。
- 栈变量改名不再只比 `stack_offset == ±offset`：优先用 ReCraft L2 行地址与 Kuna 引用地址
  求重叠（唯一最高分），地址为空时才回退旧的偏移比较。临时探针在真实 `crackme`
  项目上验证：`RenameVar { offset: 0x20 }` 现在会让 Kuna 输出
  `uint1 buffer [256]`，绑定为 `Stack { offset: 32 }`。
- 参数按 `arg_index` 绑定到 `argN`；寄存器局部按地址重叠绑定；多个 ReCraft 身份争同一
  Kuna 变量时取重叠得分严格最高者，同分放弃。
- `recraft-cli decompile --json` 的 Kuna 结果增加 `symbols` 字段。

**UI（S1）**

- `PseudoBody` 由元组改为结构体，携带 `symbols` 与 `rejected`；`kuna_finish` 保留符号表，
  通过 `kuna_cache`/`poll_kuna` 交给 `PseudoView`；不接受的 `name`/`type`/`comment`
  指令会在 Output 记录一条警告（`data-name` 等结构性碰撞不刷日志）。
- Kuna 视图不再整体只读：`RenameVariable` 通过当前结果的绑定表解析为 `RenameVar` 或
  `RenameLocalVar`；无 ReCraft 映射但带 native key 的变量走 Kuna 原生改名回退
  （见第 9 节）；绑定不唯一、结果未就绪或没有 key 时只写日志，不写 journal。
  `Trailing` 允许写回 `SetComment(Pseudo)`；`VarName` 仍不支持（Kuna 代码没有 `var_XX`）。
- Pseudo 注释不注入 Kuna 代码，由 `PseudoView` 的行尾覆盖层显示（见第 9 节）；
  `PseudoView` 新增 `set_explicit_locals`（Kuna 的 `locals` 以后端符号表为准）与
  Kuna K&R 风格签名/声明解析（声明折叠）。
- `edit`、`refresh_after_edit`（撤销/重做）清 `kuna_cache`，避免其它函数吐出旧名字/旧注释。

**已补测试**

- 适配层：3 个单元测试（声明/别名索引、唯一绑定与平局）＋原有 2 个 AArch64 集成测试。
- UI：Kuna 编辑测试覆盖参数改名+撤销、局部改名+内置后端一致性+撤销、native key 改名与
  撤销、无可写回键的拒绝、注释写回（行尾覆盖层、不触发 Kuna 重编译）+撤销、Stack
  绑定路由，以及 2 个伪 C 面板测试（Kuna 声明解析、显式 locals）。
- Kuna 过滤 UI 测试 11 passed；完整 GUI 全套 317 passed；workspace 非 UI 测试通过；
  `cargo clippy --workspace --all-targets -- -D warnings` 在默认与
  `--no-default-features` 下均通过。

**仍未覆盖（S2）**

- 没有 ReCraft 绑定也没有 native key（参数、栈/寄存器地址都为空）的极少数 Kuna 变量仍
  不能在视图改名；原生改名键基于地址指纹，Kuna 升级改变变量引用地址时需重新改名。
- 类型/签名编辑、按 Kuna token 高亮/跳转不在本次范围。
- 参数改名写的是 ReCraft `local_var` 的 `argN` 别名，不修改用户原型文本；已有自定义
  原型参数名时两套显示可能不一致，留待后续统一。

## 9. 安装版用户反馈修复（2026-12-30 晚）

安装 `recraft-v0.5.0-kuna-ai-mcp-windows-x64-setup.exe` 后反馈的四点已处理：

1. **改名后的 UI 卡顿**：`start_kuna_job` 现在只把工程路径交给后台线程，由工作线程
   `Session::open` 后完成读镜像、`session_directives`、`session_local_hints` 和 Kuna
   反编译；UI 线程不再运行约 80–140 ms 的 `pseudocode_l2`/准备逻辑。编辑后的 `reload`
   在 Kuna 模式保留当前伪 C 画面直到新结果落地，不再先清空成“Kuna 正在反编译…”。
   第二轮反馈后进一步加入**乐观本地改名**：`PseudoBody` 保留 Kuna 的变量 token 字节区间，
   改名时直接用 token 精确替换当前声明与所有使用处、更新符号表和 token 偏移并刷新视图，
   同时把别名写入 journal；正常改名不启动 Kuna job（连续改名也可立即进行）。只有新名字
   已在当前代码里出现、token 无法证明替换、清空别名或没有 token 时才回退后台重编译。
   持久化后的别名仍会在之后任何一次真正的 Kuna 反编译中由 assertions 注入复现。
2. **“变量 v3 暂无可写回 ReCraft 的绑定”**：`KunaSymbol.native_key` 为无 ReCraft 绑定
   的变量提供稳定键（栈变量 `kuna:stack:<Kuna 偏移>`，寄存器局部
   `kuna:reg:<排序后的引用地址列表>`）；UI 将改名写入 ReCraft `local_var` 表的 `kuna:`
   命名空间，适配层在每次注入时按该键匹配并生成 `name` 指令。`bytes_op` 的 `v1`
   以及 `crackme` `main` 的 `v3` 都可通过该回退改名并撤销；只有既无 ReCraft 绑定
   又无可用 native key 的极少数变量仍会提示。
3. **行尾注释变成上方块注释且触发重编译**：UI 调用新的
   `session_directives_for_view`，不再把 `Pseudo` 注释注入 Kuna；改由 `PseudoView`
   与内置后端相同的行尾覆盖层显示。编辑/删除注释走 `edit_kuna_comment`，只执行
   `SetComment(Pseudo)` 并局部刷新覆盖层，不启动 Kuna job、不丢 `kuna_cache`。
   当一行的首个映射地址与函数起点重合时，UI 行改用该行自己的另一个映射地址，避免
   覆盖层把注释挂到签名行。
4. **MCP `get_pseudocode` 缺函数名**：`recraft-query` 的 Kuna 缓存键现在包含
   `session_cache_fingerprint`（全部函数边界/名字、数据/导入名、目标函数注释、
   `data_version`），避免旧缓存只带 `sub_*` 名字；`recraft-query --features kuna`
   新增 corpus 测试断言 Kuna 输出包含 `call_str`、`str_probe`、`add_leaf` 等 ReCraft
   名称。
   **第二轮定位到的根因**：外部 MCP 服务用 `open_program` 新导入二进制时，
   `recraft-mcp::instances::analyze_session` 只做了 `analyze/persist/extract_strings`，
   没有像 CLI `analyze` 和 GUI 导入流程那样调用
   `recraft_decompile::signature::apply_builtin`，所以新工程里没有 `main`、`puts` 等
   内置签名名（`get_pseudocode addr=main` 会直接报 unknown symbol）。现在已在
   `analyze_session` 补上该调用，并增加 `fresh_import_recovers_builtin_function_names`
   测试（默认与 Kuna feature 均通过）。进一步地，`open_program` 打开**已有**工程时也会
   补跑一次 `apply_builtin`（保留用户名称/原型，不需要调用者传 `analyze: true`），并增加
   `existing_project_recovers_builtin_names_on_open` 测试覆盖旧 MCP 导入的工程。
   升级后重启旧的 MCP 进程即可；旧工程再 `open_program` 一次就会补齐名称。

5. **数据/全局符号（`dat_...`）改名报“没有可写回 ReCraft 的绑定”**：这类名字不是局部
   变量，不在 `KunaSymbol` 表里。Kuna 视图现在在局部表未命中时，会先按 ReCraft 名称表
   精确匹配地址，再解析 Kuna 默认地址标签（`dat_<addr>`、`byte_<addr>`、`sub_<addr>` 等，
   要求地址落在已映射段内），然后通过 `Command::Rename { addr, name }` 写回 journal 并
   重新注入 Kuna；`dat_1400183a0` → 任意新名字即可生效。新增
   `kuna_data_label_rename_writes_through_rename` 测试（corpus 的
   `dat_140003028` → `g_counter`）。仍无法解析成有效地址的标识符（例如无对应地址的结构体
   字段名）会继续给出明确提示。当时数据标签改名仍走后台 Kuna 刷新，不像局部变量那样即时。

6. **数据标签改名反应仍然慢**：数据/全局标签的 token 之前没有进入即时改名的 token 表，
   所以每次改名都执行 `edit` 并启动一次后台 Kuna 反编译（约半秒）。现在
   `PseudoToken` 也收录 Kuna 中 `variable=None` 的 `Variable` token（无局部符号绑定的
   全局标签），`rename_kuna_tokens` 支持按目标地址名称替换这些 token，并同步移动同一行
   后续 token 的字节偏移。解析到 ReCraft 地址后先尝试 token 即时替换与 `Rename` 写回；
   只有新名字冲突、要清空别名，或替换后仍残留同名标识符时，才回退到后台 Kuna 刷新。
   全局标签可能被多个函数引用，即时改名成功后会清空全部 Kuna/内置伪 C 缓存，只保留
   当前函数的更新结果。`kuna_data_label_rename_writes_through_rename` 现在连续执行
   `dat_140003028` → `g_counter` → `g_total` 并断言不启动 Kuna 任务，再清缓存重跑 Kuna
   验证新名字仍被注入。另新增 `kuna_same_line_data_label_rename_preserves_other_tokens`
   和 `kuna_crackme_main_data_labels_rename_instantly`：前者验证同一行两个数据标签互不
   干扰；后者使用与 `crackme_win_x64.exe` 相同的真实 crackme 夹具，在 `main` 的同一行
   依次改名 `dat_1400183a0`、`dat_140018380`，断言立即生效且不启动 Kuna 任务。

7. **输出窗口双击后反编译报 `0x13` 未映射**：输出面板和“本地类型”面板复用了
   `text_pane`，而该组件把每行第一个字段当作可跳转的代码地址。输出行的第一个字段其实
   是日志序号（第 20 行即 `0x13`），结构体行则是结构体大小或字段偏移；双击它们会把
   这个整数当作地址传给 `jump_to`，进而让 Kuna 尝试反编译 `0x13`。现在只有十六进制
   面板（行键确实是真实地址）会安装点击跳转处理，输出和结构体面板保留悬停高亮但不再
   跳转。新增 `output_and_struct_rows_do_not_navigate_to_row_keys` 回归测试：先验证
   输出第 20 行（日志序号 `0x13`）和结构体首行不会改变当前地址，再验证十六进制行仍能
   正常跳转到其地址。

8. **导入窗口点击没有反应**：导入/导出/名称/段列表共用 `list_pane`。点击行时
   `jump_to` 确实把地址改成了对应的 IAT 槽位，但这些面板与反汇编共用主区的标签页；
   除了字符串面板，其余列表都没有设置 `focus_request = Some(Pane::View)`，所以界面
   一直停在导入页，看起来像点击没有反应。现在 `list_pane` 的点击会请求切换到反汇编
   标签页并通知工作区；函数列表和十六进制行的导航也补上同样的切换请求（字符串仍保持
   单击选中、双击打开反汇编的既有语义）。新增
   `imports_row_click_jumps_to_iat_and_raises_listing` 回归测试：点击真实 crackme
   的第一条导入，断言当前地址变成其 IAT 地址且 `focus_request` 为
   `Some(Pane::View)`；修复前该测试能稳定复现 `focus_request == None`。

9. **导入窗口对齐 IDA 8.3**：参考本机 IDA Pro 8.3 打开 `crackme_win_x64.exe` 时
   的 Imports 标签，表格列为 `Address / Ordinal / Name / Library`：地址是 16 位
   十六进制；具名导入的 Ordinal 留空（PE hint ordinal 不算序号导入）；只按序号导入的
   条目把序号放在 Ordinal 列；Library 去掉 `.dll` 后缀（`KERNEL32.dll` 显示
   `KERNEL32`）；行按 IAT 地址排序。IDA 中单击只选中行并在底部显示 `Line N of M`，
   双击才跳到 IAT 对应的 `.idata` 槽位并激活反汇编视图。ReCraft 现在同样实现：新增
   `ImportRow`、`import_rows` 与 `imports_selected`；导入表保留 ReCraft 的 Ctrl+F
   过滤条，中文表头为“地址/序号/名称/库”，英文对应 IDA 的四个列名；行首增加绿色
   导入箭头标记。测试：
   `import_rows_show_idas_columns` 验证列语义与 `.dll` 去除；
   `imports_pane_matches_ida_table_and_follows_on_double_click` 验证真实 crackme
   的表头、首行内容、单击选中并显示“行 2 / 78”、双击后跳到 IAT 且
   `focus_request == Some(Pane::View)`。此轮只构建可运行的 exe，不生成安装包。
