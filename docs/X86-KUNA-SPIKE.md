# x86 Kuna SLEIGH 可行性试验（spike）

状态：目标 B 已完成并在**本地 `main`** 落地（未 push）。默认 x86/x64 后端为
Kuna SLEIGH，`iced-x86` 已从 Cargo 清单与 `Cargo.lock` 移除。下面第 3–10 节保留
迁移过程的测量与差异收敛记录，第 11 节是最终迁移与验收结果，第 12 节记录
p-code 效果集迁移，第 13 节记录效果缓存的性能优化。

## 问题

把 x86/x86-64 解码从 `iced-x86` 换到 Kuna 的 Rust SLEIGH 运行时，第一步要先回答：

1. Kuna 能否编译并加载 Ghidra 的 x86-64 SLEIGH 规格？
2. 解码结果的长度、控制流与直接分支目标是否与 iced-x86 一致？
3. 能否生成 p-code，作为后续精确语义/flag 建模的来源？
4. 对 ReCraft 的集成与性能意味着什么？

## 已做的试验

### 1. 编译和加载 x86-64 规格

- `vendor/kuna/specs/Ghidra/Processors/x86/data/languages/` 加入 Kuna 仓库的 Ghidra
  12.1.2 x86 SLEIGH 规格（48 个文件，约 2.4 MB；AVX/AVX2/AVX-512 等 `.sinc` 在内）。
- `kuna specs x86-64.slaspec` 用 Kuna v1.1025 的 Rust `slacomp` 成功编译，退出码 0，
  编译耗时约 0.6 s，产物 `x86-64.sla` 为 **511,457 字节**（AArch64 的 `.sla` 是
  501,236 字节）。编译器有若干 warning（NOP constructors、pcRelSimm32 table、
  unused temporaries 等），没有失败。
- 默认的 `ContextInternal` **不能**直接得到 x86-64：同一份 `.sla` 会把 `55` 解成
  16 位 `PUSH BP`，`48 89 e5` 解成 `DEC AX; MOV BP,SP`。按 `x86-64.pspec` 设置：

  ```text
  longMode=1, addrsize=2, opsize=1, rexprefix=0
  ```

  之后 `55` 是 `PUSH RBP`，样例指令都按 64 位解码。也就是说，若后续接入，架构初始化
  必须同时读取/映射 pspec 的 `<context_data>`；只嵌入 `.sla` 不够。

### 2. 固定样例与 p-code

`crates/recraft-decode/tests/x86_kuna_probe.rs` 的样例覆盖：
`push rbp; mov rbp,rsp; sub rsp,0x20; mov rax,[rbp+8]; add rax,rcx; jz +5;
call +0x10; leave; ret; movzx eax,al; pxor xmm0,xmm0; lea rax,[rcx*4+0x10];
mov dword ptr [rbx+rcx*4],1`。

- 13 条指令的 `(length, mnemonic, body)` 与预期逐项一致；条件跳转/调用目标分别是
  `0x1016` / `0x1026`。
- `Sleigh::one_instruction` 对 `mov rax,[rbp+8]` 返回 4 字节 p-code，并出现
  `CPUI_LOAD`；对 `add rax,rcx` 返回 3 字节 p-code。说明 p-code 可用，不只是文本。
- 生产代码尚未消费这个 p-code；这里的 p-code 试验只验证“能生成”。

### 3. 与 iced-x86 的影子对比

从仓库自己的 `corpus/build/x64/corpus.exe` 提取 `.text` 的 1,503 字节（源文件与提取
字节的 SHA-256 见 `crates/recraft-decode/tests/fixtures/README.md`），以 iced-x86
为当前生产 decoder 的 oracle，在同一虚拟地址（`0x140001000`）线性扫描：

- iced 在 `+0x580` 报 invalid（之后是 section 尾部 padding/data），所以实际比较
  可解码前缀 **1,408 字节**；
- 共 **596 条指令**，逐条比较：长度全部一致（**596/596**）；
- flow 分类与直接分支目标：对 iced 归为可比较类别的 **397 条**全部一致
  （其余 199 条 iced 归为 Interrupt/Exception 等本探针未映射的类别，仍比较长度和
  p-code）；
- 对 596 条指令都调用 `one_instruction`：全部成功，p-code 长度等于指令长度。

复现：

```powershell
cargo test -p recraft-decode --test x86_kuna_probe
```

### 4. 吞吐量微基准（release）

同一组 596 条边界 × 200 次，共 119,200 条指令，单机单次结果：

| 路径 | 总耗时 | 每条 | 相对 iced decode |
|---|---:|---:|---:|
| iced-x86 `Decoder::decode()` | 945 µs | 8 ns | 1× |
| Kuna `print_assembly_structured`（含文本与 pieces） | 121.94 ms | 1,023 ns | 129× |
| Kuna `one_instruction`（p-code） | 113.09 ms | 949 ns | 120× |

这不是完全同口径的对比：iced 列只做 decode，没有格式化；Kuna 列包含打印/构造
structured assembly，p-code 列包含生成原始 p-code。它说明的是 **decode 层实现
成本**；iced 的 neutral 路径本身也包含较多的 `InstructionInfoFactory` 工作，所以
真正迁移到 neutral 层的差距要小得多，见第 6 节（完整适配器约为 iced neutral 的
3.6 倍，而不是 129 倍）。

复现：

```powershell
cargo test -p recraft-decode --release --test x86_kuna_probe `
    bench_kuna_vs_iced_decode -- --ignored --nocapture
```

### 5. 最小 neutral 适配器原型与字段级对比

`crates/recraft-decode/src/x86_kuna.rs` 是 spike 分支上的实验模块
`recraft_decode::x86_kuna`，提供：

```rust
pub fn decode_x86_64(bytes: &[u8], addr: Address) -> Option<DecodedInsn>
```

它把 Kuna 的 `StructuredAssembly` 转成 ReCraft 的 neutral `DecodedInsn`（长度、
mnemonic、flow、branch target、operands、reads、writes）。实现要点：

- 与 A64 相同，每个线程缓存一个 Kuna `Sleigh`，内嵌 `x86-64.sla` 并应用
  `x86-64.pspec` 的四个上下文默认值；这使它成为可实际重复调用的适配器，而不是
  只能跑一次的手写探针。
- 用 `StructuredAssembly.pieces` 的根 `operand` 索引分组，再按 body span 排序；
  `Register` / `Constant` / `Address` piece 分别映射到 neutral 操作数。
- 从 x86 文本重建 `Memory { base, index, scale, disp, size }`；对
  Ghidra 把 RIP 相对基址折叠进绝对 displacement 的情况补回 `base: Some("rip")`。
- 规范化 Kuna/Ghidra 与 iced 的命名差异：`Jcc`/`CMOVcc`/`SETcc` 条件别名、
  `.lock`/`.rep` 后缀、`r8b..r15b` → `r8l..r15l` 等。
- reads/writes 目前是**从显式操作数推导的启发式**（move/算术/移位/栈/返回/zero
  idiom 等），不是 p-code 推导。
- 第一版已通过环境变量开关接入 x86-64 的 `SessionView::decoded_at` 与
  `Session::disasm`（见第 7 节）；它仍**没有**接入 `decode()` / iced `Insn` /
  `insn_at`，x86 lifter、CFG 与反编译仍消费 iced 元数据。

同一 `corpus.exe` 的 596 条指令对 iced `Insn::neutral()` 做全字段对比：

| 字段 | 匹配 |
|---|---:|
| len | 596/596 |
| mnemonic | 596/596 |
| flow | 596/596 |
| branch_target | 596/596 |
| operands | 594/596 |
| reads | 596/596 |
| writes | 596/596 |
| 全部字段一致 | 594/596（99.66%） |

剩余 2 条都是**文本/pieces 丢失的编码信息**，不是 flow 或结构不兼容：

1. `+0x316` 多字节 NOP 的内存宽度：iced `size=2`，Kuna structured 给 `size=4`。
2. `+0x338` `and ecx, imm8` 的符号扩展：iced `Immediate(-8)`，Kuna
   `Constant` 给出 `4294967288`（文本层没有 imm8 符号扩展信息）。

为避免只对 596 条语料过拟合，还从 `main` 的 `corpus/build` 提取三个真实样本的
`.text`（**不入库**，由环境变量指定原始 `.text` 与 VA）做 held-out 对比：

| 样本 | 指令数 | operands | reads | writes | 全部字段 |
|---|---:|---:|---:|---:|---:|
| `crackme.exe` | 26,155 | 25,970 | 25,938 | 25,922 | 25,645 |
| `naming.exe` | 13,303 | 13,227 | 13,247 | 13,250 | 13,140 |
| `corpus-rust.dll` | 23,592 | 23,547 | 23,392 | 23,523 | 23,318 |
| 合计 | 63,050 | 62,744（99.51%） | 62,577（99.25%） | 62,695（99.44%） | 62,103（98.50%） |

三个 held-out 样本的 `len`、`mnemonic`、`flow`、`branch_target` 都是
**63,050/63,050**。差异主要集中在：

- operands：多字节 NOP 宽度、符号扩展 imm8（以及类似编码丢失）；
- reads/writes：GS 等段前缀读取、`cmpxchg`/string/mul/div/cpuid/rdtsc 等隐式效果、
  部分 `cmov` 语义，因为当前效果集是启发式而不是 p-code。

这些结果说明：**结构化操作数/内存/分支的文本重建已经可行，但效果集需要改用
p-code，段前缀与立即数编码信息需要额外通道/编码回退。**

复现 held-out（先提取 `.text`，环境变量为示例）：

```powershell
# $text 是样本的 .text 原始字节；$va 是 .text 的 RVA + ImageBase
$env:RECRAFT_X86_HELDOUT_TEXT = 'C:\temp\crackme.text.bin'
$env:RECRAFT_X86_HELDOUT_VA = '0x140001000'
cargo test -p recraft-decode --test x86_kuna_probe `
    x86_kuna_adapter_held_out_shadow -- --ignored --nocapture
```

### 6. neutral 层吞吐量基准（release）

同一组 596 条边界 × 200 次（119,200 条），单机单次结果。iced 从已缓存的 `Insn`
调用 `neutral()`（生产中 `SessionView` 会缓存 `Insn`）；Kuna 列是完整适配器
（structured decode + 文本/pieces 解析 + 启发式效果集）：

| 路径 | 总耗时 | 每条 | 相对 iced neutral |
|---|---:|---:|---:|
| iced `neutral()`（从缓存 `Insn`） | 68.89 ms | 578 ns | 1× |
| iced `decode + neutral`（未缓存） | 78.61 ms | 659 ns | 1.14× |
| Kuna 完整适配器 | 249.86 ms | 2,096 ns | **3.6×** |

所以迁移到 neutral 层的差距是约 **3.6 倍**，不是第 4 节 decode-only 对比显示的
129 倍；后者主要是 iced 的 decode 极快而 Kuna structured decode 包含文本构造。
3.6 倍仍是应认真处理的性能风险，但是否可接受必须看真实分析/反编译/UI 路径的
端到端基准，不能只看 decode-only 微基准。

复现：

```powershell
cargo test -p recraft-decode --release --test x86_kuna_probe `
    bench_kuna_adapter_vs_iced_neutral -- --ignored --nocapture
```

### 7. 第一版可试用接入：Kuna x86-64 反汇编开关

在 spike 分支上已经加入第一版可试用接入，默认完全向后兼容：

- 环境变量 **`RECRAFT_X86_BACKEND=kuna`**（大小写不敏感）启用；未设置或值为
  `iced` 时仍走原来的 iced-x86。仅 `Arch::X64` 生效，x86 32-bit 与 AArch64 不变。
- `SessionView::decoded_at` / `Session::decoded_at`：x64 经
  `x86_kuna::decode_x86_64` 生成 neutral；`SessionSnapshot` 的默认 `decoded_at`
  也走同一开关。
- `Session::disasm`：x64 经 `x86_kuna::decode_x86_64_full` 显示 Kuna 原始小写
  mnemonic/body；直接分支目标名以 `  ; <symbol>` 追加；literal comment 暂时为空。
  CLI `disasm` 和 GUI 列表都走这里。
- 第 7 节仅描述列表/neutral 第一版；紧随其后的第 8 节已经把 x86 lifter 与 CFG
  在 Kuna 模式下切到 neutral。`decode()`、iced `Insn`/`insn_at` 以及部分反编译
  启发式仍消费 iced 指令。

可直接看到的效果（crackme.exe 的 `entry`，同一地址）：

```text
iced: sub rsp, 28h                 kuna: sub rsp,0x28
      call sub_140001678                 call 0x140001678  ; sub_140001678
      je  short loc_140001466            jz   0x140001466
      mov rax, gs:30h                    mov rax,qword ptr gs:[0x30]
```

开关模式在 crackme 的 CLI 反汇编上验证：入口前 25 行的地址序列一致；`--count
2000` 时两边产出的 2,076 个地址行序列一致（Kuna 指令长度与 iced 匹配）。显示差异
主要来自 Kuna 原始风格：`0x` 十六进制、`qword ptr`/`byte ptr`、`jz` 这类别名、
逗号后无空格。CLI 中直接分支符号以注释形式追加。

试用：

```powershell
cd D:\files\projects\ReCraft\.agents\worktrees\x86-kuna-spike
$env:RECRAFT_X86_BACKEND = 'kuna'
.\target\debug\recraft-cli.exe disasm corpus\build\real\crackme\crackme.rcraft --count 30
.\target\debug\recraft.exe   # 打开同一项目后看反汇编列表
```

TODO/边界：Kuna 模式没有 literal（字符串字面量）注释；其反汇编文本未追随 iced 的
IDA 格式。x86 反编译的 lifter/CFG 接入见第 8 节。

### 8. 第二版：x86 lifter 与 CFG 接入 Kuna

`RECRAFT_X86_BACKEND=kuna` 现在还会切换 x86 反编译的核心路径：

- 新增 `crates/recraft-ir/src/x86_insn.rs`：内部 `X86InsnView` 抽象出 lifter 需要
  的操作数/内存/立即数/流动信息，原 `Lifter` 逻辑同时服务 iced `Insn` 和新的
  `KunaInsn`（`Lifter::lift_kuna`）。`KunaInsn` 只把 neutral 操作数映射成 iced 的
  `Mnemonic`/`OpKind`/`Register` **分类枚举**，不调用 iced 解码器。
- `KunaInsn` 保留 Kuna 的 FS/GS 段前缀、REP/LOCK 标记，并把内联汇编回退文本规范化
  成 iced 风格（`lock cmpxchg ...`、不带 `qword ptr`、标准逗号/空格），使下游
  `_InterlockedCompareExchange*` 等重写规则继续生效。
- `lift_block`、`pseudocode_l0`、`l2::lift_function`、`quality` 的 x86 路径都增加
  Kuna 输入分支。
- `build_cfg` 把 neutral CFG builder 同时用于 AArch64 和 x64 Kuna；x64 neutral 侧
  补了 Pattern A（绝对指针表）和 Pattern B（MSVC 32 位 image-relative 表）的跳转表
  识别与 selector 回溯。x64 Kuna CFG 因此恢复了 `strpbrk` 的 70 个块/91 个 goto
  （曾退化成 23 个块/2 个 goto），现在该函数 L2 输出与 iced 完全一致。
- 仍未切换：`decode()`、iced `Insn`/`insn_at`，以及 prologue/frame/signature 等
  仍直接查询 iced `insn_at` 的反编译启发式；它们继续辅助 Kuna 模式下的反编译。

验证结果（crackme，`recraft-cli decompile --l2`）：

> 以下是第二版刚接入时的基线；第 9 节修复了其中的格式/常量差异，最终结果以第 9 节为准。

- `recraft-ir` 67 项测试通过，新增 iced/Kuna 等价性测试覆盖探针的 13 条指令序列和
  FS 段访问（两种输入 lift 出的 `LiftedInsn` 与表达式 arena 完全一致）。
- crackme 全部 495 个函数：**401 个 L2 输出与 iced 逐字节相同，94 个不同，0 个命令
  失败**。差异主要是 Kuna 把 32 位逻辑立即数表示为 `0xffffffff` 而 iced 的立即数
  形式给出 `-1`（低位比特/语义相同，但会影响化简/打印）、未建模分支的内联文本
  少 `short`，以及部分变量类型/内联汇编风格差异。
- L2 lint：两种模式都退出 0、0 findings；iced 22 条 warnings/14 个函数，Kuna 25 条/
  15 个函数（均为 raw-register advisory）。
- metrics：两者都是 495 函数、465 structured/495（0.93939）、6 个 switch；
  Kuna 覆盖率 0.98577 vs iced 0.98582，intrinsic 338 vs 337。

同样的试用方式，直接看 Kuna 反编译：

```powershell
$env:RECRAFT_X86_BACKEND = 'kuna'
.\target\debug\recraft-cli.exe decompile corpus\build\real\crackme\crackme.rcraft --addr entry --l2
```

### 9. 差异收敛：32 位立即数、内存宽度与内联汇编文本

第 8 节接入时，旧 corpus 工程（495 个函数）的 iced/Kuna L2 输出有 94 个函数不同。
本轮按差异分类修复：

- **32 位立即数符号恢复**：Kuna 把 sign-extended imm8 表示为正的 32 位位模式
  （例如 `or r9d, -1` 变成 `0xffffffff`），lifter 因此无法做 `x | -1` 等化简。
  `KunaInsn::immediate_value` 现在结合指令尾部的原始字节区分 imm8 与 imm32/imm16，
  只在目标是 16/32 位且指令以 imm8 结尾时恢复符号扩展；`mov eax, 0xffffffff`、
  imm32 形式的 `or r9d, 0xffffffff` 仍保持无符号位模式。
- **缺失内存宽度**：`bts [rcx], eax` 这类 Kuna constructor 不打印内存 size keyword。
  adapter 现在在“只有一个未定宽内存操作数 + 一个已定宽寄存器操作数”时，用寄存器
  宽度补全内存宽度（`lea` 除外）；否则 lifter 会因 `memory_size_bytes` 为空而回退
  成 `__asm`。
- **内联汇编文本**：短分支才追加 `short`，并且只对直接近分支追加（间接 `jmp rax`
  不加）；`rep stos*` 的隐式寄存器目标补成 `[rdi]`；内存表达式去掉 `*1` 并把
  `+-` 规范为 `-`。这些文本会进入未建模指令的 `Stmt::Intrinsic`，下游结构改写
  依赖其 iced 风格。

验证结果：

- 旧 corpus 工程（495 个函数）：**495/495 个 L2 输出与 iced 逐字节相同，0 差异、
  0 失败**（此前是 401 相同 / 94 差异）。旧工程是预分析项目；同一 SHA-256 的 exe
  重新 analyze 后得到 518 个函数。
- 重新 analyze 的 `crackme_win_x64.exe`（518 个函数）：修复过程中差异数
  **11 → 3 → 0**；最终 **518/518 个 L2 输出逐字节相同，0 失败**。`main` 的
  L0/L1/L2 均已一致。
- L2 lint：两种模式输出**完全一致**，退出 0、518 个函数、0 findings、23 条
  raw-register warnings / 15 个函数。
- metrics：两种模式输出**完全一致**：coverage 0.98593、23,952 条指令、
  337 条 intrinsic、488/518 structured（0.94208）、6 个 switch。
- `recraft-ir` 70 项测试通过；`x86_insn` 新增了 sign-ext 立即数、short/REP asm
  文本和 BTS 缺失宽度等回归测试。
- 门禁：`cargo fmt --check`、workspace clippy、license、`cargo test --workspace`、
  UI/CLI 构建全部通过。

### 10. x86-32 接入与全语料验收

在此之前 Kuna 只支持 x86-64。为了将来能真正删除 iced，32 位支持也补齐了：

- 用 Kuna v1.1025 编译了 `x86.sla`（来自 `x86.slaspec`，457,364 字节，0.55 s；
  同样只有 NOP/pc-relative 等警告），与 `x86-64.sla` 一起 vendored。两个规格各有
  线程本地 `Sleigh` 引擎，按 `Mode` 选择；32 位应用 `x86.pspec` 的
  `addrsize=1, opsize=1`，64 位应用原来的四项默认值。
- `X86KunaInsn`/`KunaInsn` 携带 `Mode`；`SessionView::decoded_at`、反汇编、lifter、
  CFG 与 `quality` 的开关扩展到 `Arch::X86 | Arch::X64`；neutral CFG 的跳转表检测
  也覆盖了 32 位绝对表。32 位样例解码测试覆盖 `push ebp; mov ebp,esp;
  sub esp,0x10; lea eax,[ecx+1]; ret`。
- 32 位 golden 暴露并修复了几处 iced/Kuna 文本差异：
  - neutral CFG 的跳转表检测原来只进 x64 分支，32 位的 `jmp [eax*4+table]`
    因此没有恢复；现在 `corpus86` 的 `switcher`/`switcher_big` 跳转表正常。
  - 32 位负 displacement 在 Kuna 文本里是正的 `0xffffff00` 形式，asm 规范化中
    按 `-0x100` 还原（`dispatch`）。
  - 只有寄存器参与时才省略内存 size keyword；`div qword ptr [rcx]`、x87
    `fnstcw`/`fldcw` 等按 iced 的显示规则保留或省略。x87 的 `float ptr`、
    `st0`、隐式 `st` 操作数按 iced 风格规范化（`float_math`）。
- 全语料验证：
  - 8 套 golden 共 **935 份**（notepad 518、crackme 160、corpus 31、corpus86 32、
    go 60、elf 53、elf-cpp 24、elf32 57）在 iced/Kuna 两种模式下都通过；
  - 8 套语料的 `lint --level l2` 与全函数 `metrics --max-functions 0` 输出和退出码
    在两种模式下完全一致；
  - 验证用工程来自 main 的 `.tmp` 副本或重新 analyze（crackme 用新分析的 518
    函数工程，ELF-C++ 从 `libcorpus-cpp.so` 重建）；临时数据不入库。

### 11. 默认切换到 Kuna 并移除 iced-x86

目标 B 的最终迁移完成：

- **解码与列表**：删除 `recraft-decode` 的 `Insn`/`decode()`/`DecodeCache` 和 iced
  `Formatter`。`SessionView::decoded_at` 对 x86/x64 直接走 Kuna；
  `Session::disasm` 使用新的自有 `Formatter`（规范 mnemonic/REP/LOCK/短路分支、
  IDA `h` 十六进制、分支/数据符号、绝对内存 `cs:`/`ds:` 与 immediate `offset`）。
  `Session`/`SessionSnapshot` 按地址缓存 Kuna 结果。
- **IR**：x86 lifter 使用 IR 自己的 `Mnemonic`/`OpKind` 与 `Option<RegView>` 接口，
  `Lift::lift_kuna` 是唯一 x86 入口；`reg::from_name` 独立映射寄存器名并兼容
  `r8l`/`r8b` 两种写法。
- **分析/反编译/辅助路径**：`prologue`、`shape`、`delphi`、`boundaries`、
  `scan_function`、`structuring`、`signature`、L2/quality/启动识别等均改为
  `DecodedInsn`/Kuna 输入；CFG 的 neutral builder 成为唯一实现（含 x86 跳转表
  与栈延续跳转边）；core/UI/query 的 rewind、xref、操作数跳转等不再经过 iced。
- **依赖**：`iced-x86` 已从 workspace crate 清单与 `Cargo.lock` 移除；旧试验探针
  改写为 Kuna 回归测试，不再依赖 iced-x86。

验收（2026-12-27，无环境变量，默认配置即 Kuna）：

- `cargo test --workspace` 全部通过；`cargo fmt --check`、workspace clippy
  `-D warnings`、license 检查、`cargo build -p recraft-cli -p recraft-ui` 通过。
- 8 套 golden 共 **935 份**在默认 Kuna 下全部匹配：notepad 518、crackme 160、
  corpus 31、corpus86 32、go 60、elf 53、elf-cpp 24、elf32 57。
- 端到端冒烟：全新 analyze `crackme_win_x64.exe` 得到 518 个函数、624 个字符串、
  173.7 ms（debug CLI）/ 151.9 ms（release CLI）；迁移前同机 debug iced 114.0 ms、
  未缓存的 Kuna 250.7 ms。release CLI/UI 构建通过。
- 解码/neutral/IR/格式化的回归测试改用 Kuna-only fixture；覆盖 x86-32 与 x86-64、
  FS/GS 段访问、sign-ext 立即数、short/REP/绝对内存符号、CFG 文本一致性。

### 12. 用 Kuna p-code 替换 x86 效果启发式

第一阶段 p-code 工作已完成：

- `recraft-decode` 新增 `PcodeEffectEmitter`，通过 `Sleigh::one_instruction` 读取每条
  指令的 `OpCode`/`outvar`/输入 varnode，使用 Kuna 的寄存器名映射提取真实
  `reads`/`writes`。每次翻译前保存上下文快照、翻译后恢复，避免 p-code 的上下文
  commit 污染按地址渲染的解码缓存。
- 归一化处理：过滤 flags 与 RIP/EIP/IP；`FS_OFFSET`/`GS_OFFSET` 映射为 `fs`/`gs`；
  SLEIGH 的 XMM/YMM/ZMM lane 子寄存器折叠回完整向量寄存器；64 位模式下 32 位
  写入折叠为父寄存器；同一指令内先写后读的寄存器 varnode 视为内部依赖，不计入
  输入；保留 `xor/sub/pxor` 等 zero-idiom 的“只写不读”语义；`nop` 保持零效果。
- 旧的 `effects` 启发式保留为 `fallback_effects`，仅在 Kuna 结构化解码成功但 p-code
  翻译失败的异常情况下兜底；corpus fixture 的 596 条指令全部走 p-code（0 fallback）。
- 回归测试覆盖 37 条代表性 x86/x86-64 指令（含 mul/div、cmpxchg、xadd、字符串、
  rdtsc/cpuid、段访问、32 位模式、zero-idiom 与部分寄存器写入）的精确 reads/writes；
  corpus fixture 596 条指令逐条断言 p-code 可用。
- 与旧启发式/iced 的预期差异：LEA 使用真实地址宽度（旧启发式会把 `[rcx]` 误报为
  `ecx`）；`iretd` 按 p-code 写 `cs`/`rsp`（旧启发式写 `ss`/`rsp`）；`cpuid` 的
  `ecx` 条件读未出现在 Kuna p-code 中；flags 和指令指针仍不进入 neutral 的
  general-register 效果集。

验收结果：

- 935 份 golden 在默认 Kuna 下仍全部匹配；全 workspace 测试通过。
- decode 32 项单元测试 + 3 项集成测试通过；`pcode_covers_the_corpus_fixture` 断言
  596/596 条指令均返回 p-code。
- 性能代价（形状缓存之前）：多出一次 SLEIGH p-code 解析后，同机 crackme 全新
  分析约 **173.7 → 358.4 ms（debug）**、**151.9 → 316.5 ms（release）**；第 13 节
  通过效果形状缓存把这项开销基本收回。

### 13. p-code 效果形状缓存与性能收尾

第 12 节的 p-code 翻译原本对每条指令都额外运行一次 SLEIGH，使分析耗时翻倍。
优化如下：

- 先解析结构化操作数，再根据指令形状构造 `PcodeEffectKey`：
  - 模式（x86-32 / x86-64）、规范化 mnemonic；
  - 前导 legacy/REX/VEX/EVEX 前缀字节（捕获 `66`/`67` 地址宽度、段/REP/LOCK 等
    可能改变隐式寄存器的编码）；
  - REP/REPE/REPNE 类别、LOCK、段覆盖；
  - 操作数形状：寄存器名/宽度、立即数是否存在、内存 base/index/scale/size、
    分支操作数类型（忽略位移、立即数值和分支目标，因为这些不改变寄存器效果）。
- 使用线程本地 `HashMap<PcodeEffectKey, PcodeEffects>` 缓存（上限 16,384，满后清空）。
  命中时跳过 p-code 翻译，只保留结构化汇编解析；未命中时才运行
  `Sleigh::one_instruction` 并用上下文快照恢复引擎状态。
- 新增缓存一致性测试：
  - corpus fixture 596 条指令的缓存结果逐条对比“强制未缓存”的 p-code 结果；
  - 覆盖相同形状不同位移/立即数/分支目标、FS 段覆盖、`rep movsb` vs `movsb`、
    `67` 地址宽度前缀、x86-32 vs x86-64、`xor eax,eax` vs `xor eax,ebx` 等键隔离。
- 性能结果（同机、crackme 全新分析，3 次运行）：
  - debug：**181.6–189.1 ms**（p-code 无缓存 358.4 ms；缓存前基线约 173.7 ms）
  - release：**153.0–159.4 ms**（p-code 无缓存 316.5 ms；缓存前基线约 151.9 ms）
  - 相比无缓存恢复约 90% 以上的额外成本；与 p-code 之前的单次解析基线只差
    约 5 ms。
- 当前优化仍保留“形状首次出现时两次解析”的最坏情况；如果未来需要进一步降低
  冷启动/全唯一形状负载，可考虑单次解析同时产出结构与 p-code，或全局共享缓存。

## 还缺什么

iced 依赖已经移除，默认 Kuna 路径通过现有 golden 门槛；后续主要是语义精度、
覆盖面和性能：

1. **操作数的类型化模型仍是从文本重建的。** `StructuredAssembly` 的 pieces 是
   文本、寄存器、常量和地址的平铺序列（带根操作数索引），没有现成的
   `Memory { base, index, scale, disp, size }` 对象；现在适配器已能从文本重建，
   但 multi-byte NOP 宽度等编码信息仍会丢失；sign-ext imm8 已在 lifter 侧用原始
   字节恢复，但 neutral 字段仍保留 Kuna 的无符号位模式。
2. **p-code 效果集已接入，但 flags 尚未暴露。** 当前 `reads`/`writes` 只保存一般
   寄存器与 FS/GS 段寄存器，主动过滤了 CF/ZF/OF/PF 等 flags；`cpuid` 的 `ecx`
   条件读等个别 iced/Kuna p-code 语义差异仍需后续确认。下一阶段可增加独立的 flags
   效果字段，而不是塞进 general-register 列表。
3. **覆盖面**：8 套 golden（935 份）在默认 Kuna 下全部匹配；解码探针历史记录覆盖
   corpus.exe 596 条 + 三个 held-out 共 63,050 条。尚未覆盖 AVX/AVX-512、非法指令
   与异常路径的专门用例；x86-16 不在 ReCraft 范围内。
4. **性能**：p-code 形状缓存把 crackme 分析拉回到约 153–159 ms（release），
   接近 p-code 之前的 Kuna 基线；但每个新形状首次仍会做两次 SLEIGH 解析。
   Session/快照、线程本地形状缓存之外，单次解析/全局共享缓存可作为后续优化。

## 建议

- 合并前保持现有 935 份 golden、workspace tests/clippy/fmt、license 与 UI/CLI
  构建作为回归门槛；默认后端已经是 Kuna，不再有 iced 回退依赖。
- 下一阶段建议：为 flags 增加独立的 neutral 字段（复用 p-code），补充
  AVX/非法指令用例与 NOP 宽度、sign-ext 立即数等编码元数据；性能方面优先做
  单次解析/全局缓存，并建立列表/UI/批量反编译基准。

## 试验分支文件

- `vendor/kuna/specs/Ghidra/Processors/x86/`：x86 SLEIGH 规格与 `x86-64.sla`
- `vendor/kuna/specs/Ghidra/Processors/x86/data/languages/x86.sla`：32 位 x86 的
  编译规格（由 `x86.slaspec` 编译）
- `crates/recraft-decode/src/x86_kuna.rs`：Kuna x86-32/64 → `DecodedInsn` 适配器及
  Kuna 展示文本入口
- `crates/recraft-core/src/view.rs`、`session.rs`：x86/x64 neutral 解码与符号化
  反汇编列表接入
- `crates/recraft-decode/src/x86_format.rs`：不依赖 iced 的 x86 格式化器
- `crates/recraft-ir/src/x86_insn.rs`、`lift.rs`：IR 自有的指令分类、`KunaInsn`
  与唯一 lifter 入口
- `crates/recraft-ir/src/reg.rs`：neutral 寄存器名 → `RegView`（`from_name`）
- `crates/recraft-analysis/src/cfg.rs`：neutral CFG 覆盖 x64/x86-32，跳转表识别
- `crates/recraft-decompile/src/lib.rs`、`l2.rs`、`quality.rs`：lifter/CFG 的 Kuna
  分支
- `crates/recraft-decode/tests/x86_kuna_probe.rs`：Kuna-only 解码/32 位/控制流回归
- `crates/recraft-decode/tests/fixtures/x86-corpus-text.bin`：来源可追溯的 x64
  `corpus.exe .text` 前缀数据与 README
