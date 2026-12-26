<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# AArch64 解码：Kuna SLEIGH 纯 Rust 后端

2026-12-27 起，`recraft-decode` 的 AArch64 解码不再使用 Capstone。适配层的输入改为
[Noelo-Lab/kuna](https://github.com/Noelo-Lab/kuna) 的 SLEIGH 运行时（Apache-2.0），
来源、版本与本地改动见 `vendor/kuna/README.md`。

## 为什么换

- Capstone 走 `capstone-sys` 的 C 构建（Windows 上需要 MSVC/cc），并把 unsafe FFI 与
  另一套 C 运行时带进构建链；Kuna 的 SLEIGH 运行时是纯 Rust，且只依赖
  `kuna-base`/`kuna-num`/`smallvec` 等小依赖。
- SLEIGH 会把指令解成带类型的操作数片段：寄存器（含宽度）、常量、地址，以及移位、
  条件码等。Capstone 适配层此前丢掉了 `csel`/`cset` 的条件码和 `add …, lsl #1` 的
  移位修饰，反编译器只能把这些指令当 `__asm`。SLEIGH 让这些信息进入中立的
  `DecodedInsn`，A64 lifter 才能真正生成选择表达式与移位运算。
- Kuna 用它覆盖几十个处理器家族。本仓库当前只把 AArch64 接到这条运行时上；将来
  加架构时，同一套「规格 → `.sla` → 线程本地引擎 → `DecodedInsn`」路径可以复用。

## 目录与数据流

| 位置 | 内容 |
|---|---|
| `vendor/kuna/crates/kuna-base` | 地址空间、错误、marshalling 等基础类型（Apache-2.0） |
| `vendor/kuna/crates/kuna-num` | 数值语义（Apache-2.0） |
| `vendor/kuna/crates/kuna-sleigh` | `.sla` 读取、指令解码、结构化操作数（Apache-2.0） |
| `vendor/kuna/specs/Ghidra/Processors/AARCH64` | Ghidra 12.1.2 的 AArch64 规格；其中的 `AARCH64.sla` 由 Kuna v1.1025 的 Rust `slacomp` 编译 |
| `crates/recraft-decode/src/aarch64.rs` | ReCraft 的适配器：`decode_aarch64(bytes, addr) -> Option<DecodedInsn>` |

`decode_aarch64` 每次只解 4 字节，流程是：

1. 每线程一个 `A64Engine`（`RefCell<Option<_>>`），首次使用时加载嵌入的 `AARCH64.sla`。
2. 把当前指令字和地址写进 `DecodeImage` 的一指令窗口，调用
   `Sleigh::print_assembly_structured`。
3. 按顶层逗号切分 `StructuredAssembly.body`；用 `pieces` 里的寄存器/常量/地址类型
   填 `DecodedInsn`，再用助记符与 `FlowKind` 决定直接分支目标。
4. 适配层的 `register_effects` 给出 reads/writes 的小型效应模型（供分析/UI）。

`.sla` 通过 `include_bytes!` 嵌入 `recraft-decode`，运行时没有路径探测，也不启动外部
进程。

## 中立模型新增的操作数

`DecodedOperand`（`crates/recraft-decode/src/neutral.rs`）新增：

- `Shift { kind, amount }`：A64 的 `lsl/lsr/asr/ror/uxtb/uxth/uxtw/uxtx/sxtb/sxth/sxtw/sxtx`
  修饰。`amount` 是编码的移位量，不是倍数；内存索引的倍数由适配层换算成
  `Memory.scale = 1 << amount`。`movk`/`movz`/`movn` 保留旧形状（第三个 `Immediate`
  为 lane 移位量），避免改动既有 lifter 与测试。
- `Condition(u8)`：A64 条件码（`eq`=0、`ne`=1、…）。`csel`/`csinc`/`cset` 等指令的
  条件不再丢失；`crates/recraft-ir/src/aarch64.rs` 的 `code()` 同时接受旧
  `Immediate` 与新 `Condition`。
- `Raw(String)`：SLEIGH 能打印而当前模型尚未分类的文本（例如某些 SIMD 操作数），
  原样显示给反汇编视图，lifter 忽略它。

内存操作数的 `operand_text` 现在用 `scale.trailing_zeros()` 打印 `lsl #3`，不再把
倍数 8 错印成 `lsl #8`。

## A64 lifter 当前吃到的 SLEIGH 信息

- `add`/`sub`/`and`/`orr`/`eor` 与 `cmp`/`cmn`/`tst` 的第四/第三个操作数若是
  `Shift`，对右操作数生成 `Shl`/`Shr`/`Sar`（`ROR` 与扩展类暂不建模）。
- `csel`/`csinc`/`cset` 使用 `Condition(u8)` 生成 `Expr::Select`；`cset` 同时接受旧的
  `Immediate` 条件形状。
- 带 `lsl #s` 的 `ldr`/`str` 索引寻址通过 `Memory.scale = 1 << s` 进入
  `A64Lifter::address`，得到 `base + (index << s)`。
- 尚未接入 SLEIGH 的 p-code：当前只消费结构化反汇编。`Adds`/`Subs` 等会改标志的
  助记符、SIMD 语义与 ARM32/Thumb 仍在范围外（`subs`/`negs` 已按模式配对接入，
  见下一节）。

### 2026-12-27 后续：A64 lifter 的访存与缓存修正

- `ldr`/`ldur`、`str`/`stur` 的访问宽度改由寄存器宽度决定（`w` 寄存器为 4 字节，
  不再一律当 8 字节）；`ldp`/`stp` 与 `ldr`/`str` 现在会应用 pre-index
  `Memory.writeback`（`[x1, #8]!` 的 `!`，有效地址包含 `disp`）与 post-index 尾随
  立即数写回 base（`[x1], #8`、`ldp x29, x30, [sp], #0x10`）。`DecodedOperand::Memory`
  新增 `writeback: bool`；`operand_text` 会打印 `!`。`ldp`/`stp` 的第二地址是
  base + 寄存器宽度。
- `subs`/`negs` 写入目标后设置下一条 `b.cond` 的 operand 条件（与 `cmp` 同一模型）；
  `adds` 仍未接入。
- `A64Lifter` 的 64 位值缓存（`env`）不再直接相信旧表达式：写寄存器 `r` 时，
  删除所有读取 `r` 的缓存项；自引用新值（如 `sp = sp - 0x10`）不缓存。这修掉了
  旧值被重复内联的问题——8 份 golden 由 `x2 = ((x1 - 2) + 1)`（实际是连续两次减 2）
  改成正确的 `x2 = (x1 + 1)`。带 prologue 的临时夹具现在输出
  `sp -= 0x10; x29 = sp; sp -= 0x20; *(u32*)(sp + 0x10) = w0;`，而不是展开失败的
  `((sp - 0x10) - 0x20)` 地址树。
- 对应测试：`recraft-ir` 的 `a_32bit_load_and_store_use_four_bytes`、
  `pre_and_post_index_loads_write_the_base_back`、
  `a_pre_index_store_pair_decrements_the_stack_pointer`、
  `cached_values_are_invalidated_when_a_dependency_changes`、
  `subs_sets_the_condition_for_the_next_branch`；L0 的 8 份 golden 已更新。

### 2026-12-27 后续：指令覆盖、真实 Go/ARM64 与 metrics

用 `.tmp/arm64/sieve-linux-arm64`（Go 生成的 2.3 MB AArch64 静态 ELF，4544 个字符串）
作为真实样本入口，检验了 SLEIGH 解码 → 中立 CFG → A64 L1/L2 全链路：

- `recraft metrics` 的 A64 分支不再调用 x86 的 `Lifter`/`insn_at`，而是用
  `SessionView::decoded_at` + `A64Lifter` 统计可达指令和 intrinsic；
  `sieve-linux-arm64` 上为 1904 函数、92254 指令、1476 条 intrinsic、**98.4% 覆盖率**、
  1052 函数结构化（55.3%）。之前 A64 的 `instructions` 永远是 0。
- `neutral::operand_text` 用 `unsigned_abs()` 渲染 `Immediate(i64::MIN)` 与
  `Memory.disp = i64::MIN`，修复真实 Go 常量导致的 debug overflow；A64 立即数解析的
  取负改用 `checked_neg`。
- Kuna 的结构化打印对零移位会输出 `[x10, x7, LSL ]`（没有 amount）；`parse_shift`
  现在把缺失 amount 视为 `#0`，不再用 `LSL` 覆盖 index（`strb w9, [x10, x7]`）。
- 新增或补齐的提升：`b.cs`/`b.cc`（与 `hs`/`lo` 同条件）；`mul`；`sbfx`（符号位
  xor/subtract 扩展）与 `sxtw`/`uxtw`/`sxtb`/`uxtb`/… 宽度扩展别名；
  `ldar`/`ldaxr`/`ldxr`（含 b/h）、`stlr`/`stlxr`/`stxr`（含 b/h）、`ldadd*` 原子加
  （返回旧值、写回旧值+addend）；`blr` 提升为 `Stmt::CallIndirect` 并保持
  fallthrough（CFG 的 `IndirectCall` 本来就有 fallthrough 边）。
- 调用（`bl`/`blr`）与未建模指令会清空当前值缓存；`A64Lifter` 的缓存失效规则继续
  防止调用后把旧的 caller-saved 值内联。
- 注意：`b.cs`/`b.cc` 以前落在 intrinsic 分支并返回 `Flow::Fallthrough`，跳转被
  静默丢掉；现在真实建模后 Go 样本的 goto 反而更完整，因此结构化率比未建模时略低。
  其余 top intrinsic 为跨 block 共享 flags 的 `cset`/`b.ne`、`casal`、`umulh`、
  `fmov`/`fcmp`、`clz`、`br` 等；这些不在这一轮范围内。
- 跨 block 条件种子：若块 B 只有唯一前驱 P（且 B 不是入口），P 的最后两条指令是
  `cmp`/`cmn`/`tst` + 条件/无条件分支，则把该比较重新提升进 B 的 lifter 作为初始
  `cond`。分支不写 GPR，比较也不写寄存器，所以用 B 入口的寄存器重新读比较操作数
  是正确的；入口块、多前驱汇合（可能来自不同比较）不种子。`A64Lifter::
  seed_condition_from` 只接受非写入的 `cmp`/`cmn`/`tst`。临时夹具
  `cmp x0,#0; b.eq; cset x1,eq; ret` 得到
  `if (x0 != 0) { x1 = ((x0 == 0) ? 1 : 0); }`（L2 同样用 `arg1`）。Go 样本的
  inline-asm 语句 1612→1560，指令覆盖率不变（剩余 flags 共享来自多前驱）。

### 2026-12-27 后续：A64 绝对指针跳转表

Go 的 switch 常编译成如下序列（来自 `sieve-linux-arm64` 的
`internal/abi.(*Type).ExportedMethods`）：

```asm
adrp x1, #0xe0000
add  x1, x1, #0xc80
ldr  x27, [x1, x3, lsl #3]
br   x27
```

`build_cfg_aarch64` 现在在识别出该模式时：

- 在直线窗口内反向追溯（不跨控制流）`br xN` 之前最近写 `xN` 的指令，要求是
  `ldr xN, [base, index, lsl #3]`（scale=8，绝对 64 位指针表）；表基址由
  `adrp` + `add`（必要时经 `mov`、`movz`）解析为常量，加 memory disp；
- 用既有 `read_table` 读取表项，要求至少 2 个、都在函数范围内；selector 是索引
  寄存器；在 CFG 末尾生成 `jump_tables`，加入 target leader 与 `EdgeKind::JumpTable`
  边；
- `Structurer` 已经按 `cfg.jump_tables` 发射 switch，只需把 A64 的
  `__asm("br xN")` 也视为 dispatch-only 尾句，并把 `x0..x30`/`w0..w30` 视为机器
  寄存器（此前只认 x86 名）。ExportedMethods 现在输出
  `/* jump table: 9 targets, selector=x3 */ switch (x3) { case 0: goto loc_111ac; ... }`，
  原 `x1` load/`__asm("br x27")` 语句被省略。

度量：`sieve-linux-arm64` 识别 2 个 switch，可达指令从 92254 增到 93265（表目标
重新可达），结构化 1052→1050（55.1%，新目标的 goto 让两个函数失去结构化标记）。
目前只覆盖绝对 8 字节指针表；`ldrsw` + `add` 的相对表、Go 的 bounds-check 前导、
多级 split table 和 `br xN` 非表用途（接口分派、尾调用）仍未覆盖，保持 `br` 出口。

## A64 CFG 与 L1 结构化

解码器和 A64 lifter 打通后，AArch64 不再停留在平铺的 L0 视图：

- `recraft_analysis::build_cfg` 在 `Arch::Aarch64` 上走 `build_cfg_aarch64`：用
  `SessionView::decoded_at`（SLEIGH 中立解码）线性解码函数范围，在分支目标和分支
  之后切块，按 `FlowKind` 连 `Taken`/`NotTaken`/`Unconditional`/`Fallthrough` 边，
  最后按入口可达性裁掉字面量池和填充。这个 CFG 同时供 `recraft cfg`、UI 图视图、
  quality 指标与 L1 使用。`br xN` 暂按无后继的出口处理，A64 跳转表识别尚未做。
- `recraft_decompile::lift_block_aarch64` 是 `lift_block` 的 A64 兄弟函数：A64Lifter
  产出 IR，共享的 `Printer` 打印语句和条件，装成同一个 `BlockLift`；x86 专用的
  frame/参数别名/栈簿记保持默认值。`structure_aarch64` 随后复用 `Structurer` 的
  if/else/while 恢复、支配树和后支配树，不再调用 x86 的 `lift_block`。
- `pseudocode_l1` 对 A64 返回这个结构化视图；`pseudocode_l2` 再叠加下面的 L2-lite。
  两者共用同一批通用文本清理 pass（`drop_unreachable_tails`、`fold_return_*`、
  `simplify_negated_conditions`、`fold_compound_assignments` 等），x86 专用的
  frame/寄存器/spill pass 不在 A64 上跑。

对 32 函数夹具的实测：`fixture_03` 的 L0 是
`if ((x0 < 4)) goto loc_1030; x0 = (x0 + 1);`，L1 变成
`if (x0 >= 4) { x0 += 1; } return;`；`recraft metrics` 报
structured 32/32，`lint --level l1` 0 findings。临时手工样本中，循环函数输出
`while (1) { if (x0 <= 0) break; … continue; }`，带 `cset` 和 `lsl #1` 的函数输出
`w1 = ((x0 != 0) ? 1 : 0); x0 = (x0 + (x1 << 1));`。A64 golden 仍然只固定 L0 输出
（`pseudocode_l0`），所以这次不改 32 份快照。

## A64 L2-lite（参数名与返回宽度）

`crate::l2::recover_l2_aarch64` 在 A64 上补了最小一层的 L2：

- `A64Lifter` 记录“在任何写入之前被读”的 `x0`–`x7`（`arg_register_mask`），以及被
  写入/被调用清掉的寄存器集合（`written_registers`）。`ArgNames::from_aarch64` 按
  AAPCS64 的顺序把它们命名为 `arg1`…，中间缺的寄存器保持位置（`arg2=x1` 等）；
- 返回宽度来自可达指令里对 `x0` / `w0` 的最后一次写：有写则为 `int64` / `int32`，
  否则 `void`。参数类型目前一律 `int64`，不推断指针/结构体；
- `fold_return_values_aarch64` 把 x86 的 `rax`/`eax` 版本换成 `x0`/`w0`：紧邻
  `return;` 的 `x0 = expr;` / `x0 += expr;` 折成 `return expr;`；条件分支里写的
  `x0` 则保留 `return x0;`；
- `argN` 只在寄存器仍确定持有入参时使用。`aarch64_maybe_written_arg_seeds` 在 CFG
  上做 may 分析（前驱并集）并包含调用清寄存器：循环回边、分支合流后被改写过的
  参数不再打印成 `arg1`，避免“循环里第一轮是 arg1、第二轮回读的却是 x0”的错误。

例如临时手工夹具：

```c
// --l2
int64 fixture_00(int64 arg1) {
    return (arg1 + 1);
}
int64 fixture_03(int64 arg1) {
    if (arg1 >= 4 /* signed */) {
        x0 = (arg1 + 1);
    }
    return x0;
}
```

x86 的指针宽度/结构体/栈槽推断尚未接到 A64；`--l2` 对 A64 目前就是上述 L2-lite。

## 更新规格

需要更新时，先按 `vendor/kuna/README.md` 的来源与提交重新 vendoring 对应 crate，
再用同一 Kuna 版本的 `kuna specs <path>/AARCH64.slaspec` 重新生成 `.sla`（Kuna 的
release 里 `kuna specs` 是内置的 `slacomp` 别名；生成物是本地文件，不要从网上找
现成二进制）。把新的 `.sla` 放回 `vendor/kuna/specs/Ghidra/Processors/AARCH64/data/
languages/AARCH64.sla`，更新 README 的提交/版本，然后运行：

```powershell
cargo test -p recraft-decode
cargo test -p recraft-ir aarch64::tests
cargo test -p recraft-decompile the_aarch64_fixture_matches_its_snapshots
cargo test --workspace
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/check-license.ps1
```

## 已知边界

- SLEIGH 引擎按线程缓存；`Sleigh` 不是 `Sync`，不能跨线程共享。当前引擎没有显式
  复位地址相关上下文（AArch64 解码不需要），新增架构（如 ARM/Thumb 的 T 位）时必须
  重新审视这一点。
- `register_effects` 是启发式的最小模型（`bl` 写 `x30`、load-pair 写前两个寄存器、
  内存 base/index 算读），不是 p-code 的精确读写集合；分析和 UI 目前只依赖
  `FlowKind`/操作数，若以后要让 xrefs 依赖隐式寄存器，应改为从 p-code 推导。
- 适配器对内存操作数沿用旧形状（`size: 8`）；这一字段目前不被 A64 lifter 使用。
- 尚无与 Capstone 的逐架构吞吐对比。基准方式可复用
  `cargo test -p recraft-decode --release -- --ignored bench_decode_throughput` 的思路。
- A64 L2-lite 是启发式：不做寄存器宽度/符号扩展推断，不跟踪浮点参数（`v0`–`v7`），
  也不做栈槽/指针/结构体推断；返回宽度只看 `x0`/`w0` 写入，用户原型与内置 CRT
  原型的 A64 适配尚未接入。
