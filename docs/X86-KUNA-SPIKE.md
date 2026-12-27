# x86 Kuna SLEIGH 可行性试验（spike）

状态：**试验分支 `x86-kuna-spike`，未合入 main，不改变生产 x86 解码路径**。
基点为 `main` 的 `1086d8c`。生产 x86 仍使用 `iced-x86`；本分支只新增了独立探针、
影子对比测试、vendored x86-64 SLEIGH 规格与试验数据。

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
structured assembly，p-code 列包含生成原始 p-code。但数量级差距明显，而且
iced 在 ReCraft 中还会叠加自己的格式化/lifting。这个结果说明：**即使 decode 语义
可行，x86 全量换 Kuna 的性能风险也很大**，需要端到端基准（导入/分析/反编译/UI
重解码）才能判断是否可接受。

复现：

```powershell
cargo test -p recraft-decode --release --test x86_kuna_probe `
    bench_kuna_vs_iced_decode -- --ignored --nocapture
```

## 还缺什么

解码本身与 p-code 的首轮验证通过，但离“替换 x86 解码器”还有明显距离：

1. **结构化操作数不是现成的 x86 操作数模型。** `StructuredAssembly` 的 pieces 是
   文本、寄存器、常量和地址的平铺序列（带根操作数索引），没有
   `Memory { base, index, scale, disp, size }` 这种类型化内存对象。像
   `MOV RAX,qword ptr [RBP + 0x8]` 必须从文本/pieces 或 p-code 重新构造内存语义，
   还要处理段前缀、RIP 相对、SIB、不同宽度寄存器等。ReCraft 的 x86 CFG/跳转表、
   prologue 扫描、lifter 都依赖这些 iced 元数据。
2. **效果集（寄存器读写、flags、调用破坏）**需要从 p-code 或手写规则得到。Kuna
   SLEIGH 的文本/pieces 不直接给 ReCraft 现有的 `Insn` API；p-code 是可行方向，但
   “p-code → 可读 IR/寄存器效果”的翻译本身就是大工程。
3. **x86 现有主路径的 iced 耦合**：4 个 crate、14 个文件、约 185 处引用，包括
   `lift.rs` 的指令族实现、跳转表/prologue/Delphi/Go 启发式、启动代码/签名、L2/
   structuring。它们不会因为解码器换 Kuna 就自动复用。
4. **覆盖面还很小**：目前只验证了 `corpus.exe` 的 596 条指令和一个手写样例，尚未
   覆盖 AVX/AVX-512、REP/段前缀、x86-32/兼容模式、非法指令、多指令边界和异常路径；
   没有做 goldens/lint/metrics 的 x86 端到端对比。
5. **性能**：见上表，Kuna structured decode 在本微基准里比 iced decode-only 慢约
   两个数量级；这是当前最直接的 go/no-go 风险。

## 建议

- **现在不要把生产 x86 路径切换到 Kuna**，保持 iced-x86 和现有 789 份 golden 门槛。
- 如果继续试验，下一步应是一个小型 **x86 Kuna → neutral DecodedInsn adapter**：
  只做常见整数指令，产出内存/寄存器/分支/效果集并与 iced 的 `Insn` 做字段级对比，
  同时量测 ReCraft 端到端分析/反编译耗时。只有 adapter 覆盖和性能都能接受，才值得
  进入 lifter/CFG 迁移。
- 如果目标只是“去 C/Capstone 依赖”，x86 已经满足（iced-x86 是纯 Rust）；Kuna
  换 x86 的额外收益需要另外论证。

## 试验分支文件

- `vendor/kuna/specs/Ghidra/Processors/x86/`：x86 SLEIGH 规格与 `x86-64.sla`
- `crates/recraft-decode/tests/x86_kuna_probe.rs`：上下文/样例/影子对比/基准探针
- `crates/recraft-decode/tests/fixtures/x86-corpus-text.bin`：来源可追溯的 x64
  `corpus.exe .text` 前缀数据与 README

