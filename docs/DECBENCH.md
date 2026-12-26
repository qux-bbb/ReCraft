<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# DecBench 对照与本地基线（P 线）

[DecBench](https://decbench.com/) 是 Noelo Lab（UGA）维护的反编译器基准（官网 2026-12-24：
18 个反编译器、770 个二进制、96,105 个函数），按三个「完美率」指标排名——CFG 图编辑距离
（GED）、类型正确率、重新编译后的字节级一致率，外加三者的并集（Union）。它只看反编译
**文本**，因此任何反编译器都能参赛；外部提交入口在
[Noelo-Lab/decbench](https://github.com/Noelo-Lab/decbench) 的 "compete externally" 一节。
sample-set 是 250 个函数 / 223 个二进制的冻结切片，也是当前最适合做本地反馈的集合。

## 1. 已有能力与本地回路

`recraft-cli decbench <kit> -o <dir>` 已能把 eval kit 的 `functions.json` 转成套件要求的
`results/<bin>.c` + `results.json`。2026-12-26 在 Linux（Rust 1.101，release 构建）上对
sample-set 实测：

- 产出 **166 个二进制 / 166 个函数**（158 个 ELF64 x86-64、8 个 PE32 i386）；
- 57 个 ELF32 ARM 二进制（84 个目标）因为缺 ARM32 lifter 而跳过；整个导出约 39 秒，
  加入参数指针推断与后续结构修复后约 35–50 秒（视缓存）；
- `python package.py` 校验通过（`packaged 166 .c file(s)`、`functions 166/250`）。

本地评分用官方的物化树流程（Linux）：

1. 取 `noelo-lab/decbench-dataset` 的 sample-set：223 个 compiled 二进制 + 223 份
   `source_cfgs` + 已发布分数，约为 439 MB；不需要装各种反编译器的 Python 环境；
2. 把 ReCraft 导出写成 `<opt>/<project>/decompiled/recraft_<binary>.c`，函数块头为
   `// Function: <DWARF名> @ 0x<addr>`，**并用 DWARF low_pc 把 C 里的 `sub_xxxx` 重命名成真名**
   （官方 evalkit ingest 同样按地址重命名；只改块头会让 GED 用解析出的函数名找不到 source CFG）；
3. `decbench evaluate-tree tree -m ged -m type_match -d recraft -j 4`；
   `byte_match` 需要与目标匹配的编译工具链（主机 gcc、PE 的 MinGW、ARM 的交叉 gcc），缺了会
   abstain 而不是记 0。物化树没有 `.i` 源文件，type_match 走文本变量解析的 legacy 路径。

`recraft-cli decbench` 的类型拼写改写只作用于这份导出：`uint64`/`u64` 等宽度别名改成
`uint64_t` 等标准拼写（跳过字符串、字符字面量与注释，不触碰其他标识符）；GUI 与 golden
的 IDA 风格伪 C 不变。

## 2. 2026-12-26 sample-set 基线

| 指标 | 类型拼写修复前 | 类型拼写修复后 | 参数指针推断后 | 共享 return 下沉后 | 循环出口/void 返回修复后 |
|---|---:|---:|---:|---:|---:|
| GED | 23/165 = 13.94% | 23/165 = 13.94% | 23/165 = 13.94% | 28/165 = 16.97% | 30/165 = 18.18% |
| Type | 0/159 = 0%（平均准确率 0.98%） | 3/159 = 1.89%（平均准确率 11.64%） | 4/159 = 2.52%（平均准确率 12.40%） | 4/159 = 2.52%（平均准确率 12.40%） | 4/159 = 2.52%（平均准确率 12.40%） |
| Bytematch | 2/158 = 1.27%（mean 0.1363） | 2/158 = 1.27%（mean 0.1331） | 2/158 = 1.27%（mean 0.1300） | 2/158 = 1.27%（mean 0.1299） | 2/158 = 1.27%（mean 0.1300） |
| Compiles | 94/158 = 59.49% | 84/158 = 53.16% | 82/158 = 51.90% | 82/158 = 51.90% | 82/158 = 51.90% |
| Union | 23/166 = 13.86% | 25/166 = 15.06% | 26/166 = 15.66% | 31/166 = 18.67% | 33/166 = 19.88% |

- GED 分布（165 个可测）：0 → 30、1–3 → 7、4–10 → 29、11–50 → 50、>50 → 49；
  1 个函数没有 source CFG（`O2-noinline/coreutils/comm::compare_files`）。
- 按优化级别：O0 13/42（31.0%）、O2 9/39（23.1%）、O2-noinline 8/84（9.5%）；
  PE32 0/8，其余为 ELF64 x86-64。
- 对照已发布的其他反编译器：原有 **12 个「≥8 个对手 GED=0 而 ReCraft 不完美」的易题**，
  其中 7 个已修好：共享 return 下沉修好 5 个（`O0/e2fsprogs/e2fsck::print_problem`、
  `O0/diffutils/diff::read_files`、`O0/iproute2/ip::print_rta_ifidx`、
  `O0/libacl/libacl.so.1.1::acl_entries`、`O0/x0r-usb/x0r-usb::IRC_Connect`），循环出口 /
  void 返回修复再修好 `O0/findutils/find::prec_name` 与 `O2/gzip/gzip::flush_outbuf`。

### Compiles 下降不是真实回退

逐函数重算 byte_match：失去 10 个可编译函数、新增 0 个，失败原因全是
`request for member ... in something not a structure or union`。DecBench 的可编译性修复只会把它
**自己注入的伪类型 typedef** 改写成合成的 struct。旧输出里的 `int64` 曾因此被救回（把
`int64` 改成带成员的 struct，于是 `arg->field_0` 也能编译）；换成 `<stdint.h>` 的 `int64_t`
后 fixup 不再改写，反而暴露了这些原本就不合法的成员访问。要恢复只能改 DecBench 的公平修复
或让 ReCraft 真正推断出 struct；导出层不应为了这个数字绕回去使用伪类型。

### 参数指针类型推断（第一版，2026-12-26）

`crates/recraft-decompile/src/l2.rs` 的 L2 参数推断现在从三处补充指针证据：镜像 ABI 正确的
调用实参（此前 ELF 仍按 Win64 的 `rcx`/`rdx`/`r8`/`r9` 取实参，`rdi`/`rsi` 上的证据被跳过）；
内置/用户原型里的指针形参（`fopen`、`strlen`、`strcmp` 等）；直接调用同镜像 `sub_xxxx` 时
被调函数推断出的 `char*`。镜像内传播只采信 `char*`，且是弱证据：已有内存宽度证据（如
`int32*`）时不被覆盖，只读到 32 位半寄存器的 `int` 参数也不被弱指针覆盖。地址别名从直接
寄存器复制扩展到 `rax = rdi`、`lea rax, [rdi + 0x400]` 这类常数地址算术，经派生寄存器的
load/store 仍归到原参数。

相对类型拼写修复后的基线，sample-set 变了 4 个函数：`bzip2/bzip2::fallbackSort` 平均
0.111 → 0.222、`libacl/getfacl::xquote` 0 → 0.667、`libexpat/xmlwf::xcscmp` 0.5 → 1.0
（新增第 4 个 Type perfect），以及 `diffutils/diff3::output_diff3_edscript` 0.143 → 0.071
的回归（`arg3` 的 `int32*` 因新增一个字节宽证据被并成 `void*`）。Type perfect 3 → 4
（2.52%），平均准确率 11.64% → 12.40%，非零函数 76 → 77；GED 13.94% 不变；Union
15.06% → 15.66%。代价是 Compiles 53.16% → 51.90%（少 2 个）、Bytematch 平均
0.1331 → 0.1300（perfect 仍 2/158）。剩余的 `int64_t → char*` 错配大多是把参数转发给
未识别或内联的辅助函数，或只作为结构/不透明指针传递；下一步优先改进内部被调函数的类型
置信度，而不是继续放宽传播。

### 共享 return 下沉（2026-12-26）

`crates/recraft-decompile/src/structuring.rs` 在 L2 收尾新增
`fold_shared_return_into_branches`：当函数末尾是 `return vN;`，前一条顶层语句是完整的
`if`/`else` 链（可以嵌套），且每条路径都以对 `vN` 的普通赋值结束时，在每个叶子的赋值后补
`return vN;` 并删掉共享的 `return vN;`。Joern 从 C 建 CFG 时，共享 return 会多出一个合并所有
出口的块；源码在各分支直接返回时，各分支各自是 sink。该改写让两者形状一致（5 个目标的节点数
与边数都与 source CFG 完全相同）。它只处理 L2 的 `vN` 临时量；无 `else`、某路径不以该赋值
结束或不是完整 if/else 链时完全不动，L1 与 golden 不受影响。

相对指针推断后的基线，5 个 easy miss 变为 GED=0：`O0/diffutils/diff::read_files`（5→0）、
`O0/e2fsprogs/e2fsck::print_problem`（5→0）、`O0/iproute2/ip::print_rta_ifidx`（5→0）、
`O0/libacl/libacl.so.1.1::acl_entries`（5→0）、`O0/x0r-usb/x0r-usb::IRC_Connect`（9→0）；
`O0/base-passwd/update-passwd::read_shadow` 也从 9 改善到 4。GED perfect 23 → 28
（16.97%），Union 26 → 31/166（18.67%）。Type 不变（4/159 = 2.52%，平均 12.40%）；
Compiles 不变（82/158 = 51.90%）；Bytematch 平均 0.1300 → 0.1299（perfect 仍 2/158）。

### 循环多出口与 void 末尾 return（2026-12-26）

两处 L2 结构修复：

- `emit_linear` 在循环内把跳向「无语句、单后继、与已选出口具有相同 immediate
  post-dominator」的块视为另一个出口并输出 `break;`。`O0/findutils/find::prec_name`
  的循环在第二个条件相等时本应离开循环，旧输出却把它变成普通 if 并落回 while 头（死循环
  形状）。该判断只在 L2 生效，L1 与 golden 不变。
- `drop_trailing_void_return` 不再删除紧跟在复合语句后的 `return;`（例如
  `if (c) { …; return; } return;`），只删除函数体末尾的普通 return。旧 L2 删除
  `O2/gzip/gzip::flush_outbuf` fallthrough 的 return，CFG 因而少了一个 sink。

新增 2 个 GED perfect：`findutils/find::prec_name`（2 → 0）与
`gzip/gzip::flush_outbuf`（3 → 0）。GED perfect 28 → 30（16.97% → 18.18%），Union
31 → 33/166（18.67% → 19.88%）。另有部分改善：`update-passwd::read_shadow` 4 → 2、
`O2/iproute2/ip::main` 127 → 125、`O0/sysvinit/init::check_init_fifo` 29 → 26。
Type（4/159 = 2.52%，平均 12.40%）与 Compiles（82/158 = 51.90%）不变；Bytematch
平均 0.1299 → 0.1300（perfect 仍 2/158）。

## 3. 已知差距（按分数影响）

1. **GED（18.18%）**：headline 只数 GED=0 的函数。已有 30 个完美函数，原 12 个 easy miss
   中修好了 7 个（上面的共享 return 下沉、循环多出口与 void return 修复）；剩下 5 个仍是
   对手普遍能做到的结构缺口。优先修 control-flow 结构（共享 return/exit、循环退出路径、
   switch 还原等），不要只优化平均 GED。
2. **Type（perfect 2.52%）**：346 个 DWARF 参数中 253 个类型不匹配，主要是把指针参数输出成
   宽度整数：`int64_t → char*` 54 个、`FILE*` 14 个、`char**` 24 个；598 个栈变量只有 69 个
   按偏移匹配。参数指针推断第一版（见 §2）把 perfect 从 3 提到 4；下一步是改进内部被调函数
   的类型置信度与栈变量覆盖，不是继续改拼写。
   166 份输出里还有 139 个不同的 `var_XX` 只引用、未声明（86 个文件；没有可靠 prologue
   时不声明是 `declare_stack_slots` 的现有设计）。把它们合成 `uint64_t` 声明的试验只把
   Type 平均准确率 11.64% → 12.62%，不增加 perfect、不改变 Compiles，故未采用。
3. **Bytematch**：2/158；先解决类型与语义恢复，别从拼接字符串入手。Compiles 的下降见上。
4. **ARM32**：57 个二进制 / 84 个目标没有 lifter，覆盖为 0；这是覆盖面的最大单块缺口。

## 4. 决策记录

- 2026-11-14：暂不提交；先把 ARM64 与 UI 收口。
- 2026-12-26：本地 sample-set 评分回路已跑通并得到上表真实基线，仍未公开提交。类型拼写
  改动提交为 `feat(decbench)`；下一步先提高类型/结构能力，再决定是否公开提交。
  （本地评分脚本目前不在仓库里，只需要一台带 Rust、gcc 与 Python 的 Linux 机器。）
- 2026-12-26：共享 return 下沉修好 5 个 GED easy miss，Union 15.66% → 18.67%。后续仍先
  做 GED 结构缺口；继续放宽参数指针推断暂缓。
- 2026-12-26：循环多出口 trampoline 与 void 末尾 return 修复再修好 2 个 easy miss，
  Union 19.88%；剩余 5 个 easy miss 留待下一轮。
