# 质量门禁与 golden 快照（DESIGN §7.4）

反编译质量用两个可自动测量的指标 + 一组文本快照守住；数据来自已分析项目中的
`func` 表与 L1 发射器。

> **2026-12-22 更新（跨层退出、va_list、FILE*/size_t、SSE intrinsics 与 warning 收敛）**：
> L2 现在支持指针返回类型、`FILE*`/`size_t` 原型、printf 包装器的 `va_list ap;
> va_start(ap, format);`，并把纯寄存器/纯 GPR 寻址内存源（base/index*scale/disp 与绝对地址）
> SSE 运算降为 `_mm_*` intrinsic（含 VEX 移位、标量 sd/ss 算术与 FMA）
> 赋值（未降级 asm 写出的 XMM 寄存器带污染保护，避免跨越未知写的错误数据流）；`main` 的
> 跨层失败 goto 改为 flag + `break`；return 尾复制保留 `case N:` 前缀并把尾包成块，
> 修复 `strpbrk` 的 case 30/46 并清除其最后 warning；`sub_140013fa0` 从 64 处内联 asm
> 降到 15 处并清除其最后 3 条 warning；printf 包装器去掉纯拷贝/死零后只剩两个结果
> 局部与直接传参。顶层 `return` 之后的不可达尾部在方案选定后清除，同时保护 live
> 标签与括号平衡，crackme raw-register warning 先降至 81/32，再把寄存器宽乘除降为
> 显式半结果、降级简单原子操作为 interlocked intrinsic、把 MXCSR 存取映射为
> `_mm_getcsr/_mm_setcsr`，并把可见输入的 CPUID/XGETBV 映射为 `__cpuidex/_xgetbv`、
> 64 位除法映射为 `_udiv128/_div128`，在条件移动后捕获单一输出局部，并对基本 CPUID
> 叶缺 ECX 的情况显式传零子叶，当前降至 **23/15**。当前实测：
> crackme **488/518（94.2%）** 结构化、覆盖率 98.6%、goto fallback 30；
> notepad 510/518（98.5%）、99.7%，warning 35/7；corpus 31/31、
> corpus86 32/32。`lint` 的 raw-register advisory 从 crackme 285 行/46 函数降到
> **23 行/15 函数**（corpus/corpus86 均 0/0）；所有样本 invariant findings=0。
> CLI golden 八套 **935** 份全部通过；`tests/golden/aarch64` 的 32 份是
> cargo 测试直接比较的原始 L0 快照，与 CLI 规范化 L1 golden 分开。详见
> [REPORT-2026-12-21-decompile-quality.md](REPORT-2026-12-21-decompile-quality.md) §6–7。

## 指标定义

| 指标 | 定义 | v1 目标 |
|---|---|---|
| **语义覆盖率** | 1 − 包含 `intrinsic`（`__asm("...")`）的指令数 / 总指令数 | ≥ 95% |
| **结构化成功率** | L1 输出中**不含** `goto loc_*` 回退的函数 / 总函数数 | ≥ 70%（M2 退出线 ≥ 60%） |
| goto 回退函数数 | 结构化失败数量 | 越少越好 |

说明：

- 语义覆盖率按"指令是否完全建模"计；`push/pop/imul/cmov/indirect jmp` 等目前落入
  `intrinsic`，所以真实语料上覆盖率是**下界**，随 §7.2 语义表扩充而上升。
- 结构化成功率只看控制流发射：`goto` 回退意味着结构器无法证明 if/loop/switch 形状
  （不可约 CFG、复杂循环头、case 体标签等）。
- 两个指标都在 **corpus x64** 上跑，作为 CI 门禁；真实样本（notepad/kernel32）用于
  本地观察，不设阈值（ground truth 不完整）。
- 单元测试 `the_corpus_keeps_its_structured_rate_and_coverage` 的覆盖率下限是 **96%**：
  corpus 由构建机的 MSVC 现场编译，指令组合会随工具链漂移（2026-11-05 构建：x64 97.4% /
  x86 97.6%；2026-11-08 CI 构建：x64 97.0%）。96% 仍高于 DESIGN §7.4 的 95% 目标，
  能发现真实回归，又不会因为编译器升级把门禁刷红；测试会打印实测值，日志里能看到漂移。

## 命令

```powershell
recraft-cli lint <project> [--limit N] [--level l1|l2] [--json]     # 输出不变量自检
recraft-cli metrics <project> [--json]
recraft-cli metrics <project> --min-structured 0.6 --min-coverage 0.75   # 门禁
recraft-cli metrics <project> --list                                       # 未结构化函数清单（跳转数降序）
recraft-cli metrics <project> --max-functions 0                            # 全样本（默认上限 2000）
recraft-cli export-pseudo <project> --dir out --only-unstructured          # 把待改造的函数导出成文件
recraft-cli golden <project> --dir tests/golden/corpus                    # 写入快照
recraft-cli golden <project> --dir tests/golden/go --limit 60             # 大项目只取前 N 个函数
recraft-cli golden <project> --dir tests/golden/corpus --check           # 对比快照
```

`metrics` 与 `golden` 都要求先 `import` + `analyze`。

除了指标与快照，每次改动还会把真实样本的**每个函数**在三种模式下各反编译一遍
（`decompile --addr <f>`、`--structured`、`--l2`），确认没有 panic/内部错误，并检查
花括号是否配平、每个 `goto loc_...` 是否有对应标签。检查花括号时必须先去掉字符串字面量
（Go 样本里有 `"{"`、`frame={sp:`、`{index out of range` 这类常量，否则会误报）。

实测记录（2026-10-30）：notepad（MSVC，502 个函数）与 corpus-go（3261 个函数，Go
runtime/编译器产物）在三条路径上均为 **0 报错**；字符串字面量剔除后花括号全部配平，
`goto` 全部有标签。Go 样本同时是覆盖率观察点：结构化 88.9%（1779/2000 可达函数）、
指令覆盖率 98.7%。

**Rust 样本（2026-11-12，`corpus/rust/lib.rs`）**：`cdylib`，覆盖 C/Go 语料造不出的形制——
panic/unwind 机制、trait object 的 vtable 动态派发、捕获环境闭包、`format!` 背后的
`core::fmt` 单态化、同一泛型的两个实例（`max_of::<i64>` / `max_of::<u32>`）。PE 版
（rustc `-C opt-level=2`，109 KB）实测 **346 个函数 / 结构化 298（86.1%）/ 覆盖率 97.4%**
（`loc_` 标签 410、`__asm` 543），lint **0 findings**；命名来自 `cdylib` 的导出表（`rust_entry`
等 5 个 `rust_*` wrapper）。ELF 版（`corpus/build-linux.sh` 产出的 `libcorpus-rust.so`，保留
`.symtab`）**618 个函数 / 结构化 519（84.0%）/ 覆盖率 98.0%**（标签 1000、`__asm` 840，
lint 0 findings），其中 **22 个** `corpus_rust::…` 名字由 legacy Itanium demangle 还原，且
`::h<16 位十六进制>` 哈希后缀已去掉。两版都**不提交 golden 快照**——rustc 版本在 CI 镜像上
会漂，字节级 diff 只会变成噪声；门禁是「metrics 下限 + lint 0 findings + 导出名/demangle 名
断言」，Windows 与 Linux 的 CI 任务各有一段（`the_rust_elf_corpus_demangles_legacy_names`、
`rust_corpus_exports_are_named` 是两个对应的单测）。

## 当前基线（2026-10-31，三个样本）

```
functions:              31
structured:             31 (100%)
instructions:           391
intrinsic instructions: 10 (coverage 97.4%)
goto fallback functions: 0
labels:                 0
inline asm statements:  9
switch statements:      2
max nesting depth:      5 (0 functions at 8+ levels)
```

最后两行是 2026-11-04 新增的可读性指标：`switch statements` 统计 `switch (...)` 语句数
（跳表与重建出来的派发阶梯），`max nesting depth` 是全部被测函数里最深的语句缩进
（按 4 空格一级折算），括号里给出"嵌套 ≥ 8 级"的函数个数——它比单一最大值更能反映整体
控制流的可读性（notepad 2026-11-04：**14** 个 switch、最深 **52** 级、**27** 个函数 ≥ 8 级）。

下表于 **2026-11-02** 在提交 `9ae2537` 上实测（`recraft-cli metrics`）：

| 样本 | 函数 | 结构化 | 覆盖率 | `loc_` 标签 | `__asm` |
|---|---|---|---|---|---|
| notepad.exe（502） | 502 | 487（97.0%） | 99.5% | 267 | 138 |
| crackme.exe（493） | 493 | 453（91.9%） | 98.5% | 218 | 265 |
| corpus x64（31） | 31 | 31（100%） | 97.4% | 0 | 9 |
| corpus x86（32） | 32 | 32（100%） | 97.6% | 0 | 8 |
| go.exe（3261 个已定义函数） | 3261（`--max-functions 0`） | 2998 结构化（91.9%），263 个回退 | 98.8% | 1446 | 1899 |

**2026-11-03 复核（`may_post_dominators` 之后）**：notepad 仍 **487/502（97.0%）**，`loc_` 标签
**267 → 265**、`__asm` 134；Go 结构化 **2998 → 3003（92.1%）**、回退 **263 → 258**；
crackme / corpus / corpus86 的数字未变（这三套快照零变化，crackme 的 493 个函数未重测
`metrics`，160 份快照全部一致）。

**2026-11-04 复核（帧基址判定 + 常量折叠 + 派发阶梯之后）**：notepad 502 / **487（97.0%）** /
99.6% / 标签 **265** / `__asm` 134（`goto` 450 处不变），L2 文本 **29 626 → 29 442 行**（帧基址
−14、常量折叠 −184、派发阶梯 +105：`switch` 的 `case`/`break`/`}` 比嵌套 `if` 多行，换来的是
**11 层缩进变 1 层**，notepad **14 个**、crackme **4 个**函数受益；空 `else`/`void` 尾部
`return;` −90）；crackme 493 / **453（91.9%）** / 98.5% / 标签 **218 → 216** / `__asm` 265；
corpus x64 与 x86 结构化不变；Go `--max-functions 0` 结构化仍 **3003/3261（92.1%）**、回退
**258**、标签 **1446 → 1436**、`__asm` **1899 → 1897**（Go 的 switch 仍是 `jmp [table]`
未建模，`switch statements` 为 **0**；notepad **14**、crackme **6**）。快照动了 **58 个 notepad + 34 个
crackme + 2 个 corpus + 1 个 corpus86 + 6 个 go**（五处改动合计，逐条核对：帧基址 9 个、
条件/复合折叠 28 个、常量存储折叠 9 个、派发阶梯 14 个、空 `else` 1 个、复合赋值 50 个；
除阶梯、空 `else`、复合赋值外都是"赋值行的寄存器名换成字面量"或"保留仍被读的常量赋值"，
没有 goto/标签/花括号/`__asm` 行被删；复合赋值只把 `x = (x op y)` 改写成 `x op= y`），
`recraft-cli lint` 五个样本仍 **0 findings**（notepad 1 004 + crackme 986 +
corpus 62 + corpus86 64 份文本，另抽查 kernel32 5 134、user32 6 080、advapi32 3 722 份文本），
785 份快照全部 `--check` 通过。**注意**：`--check` 前必须用当前构建重跑一次 `analyze`，否则项目里
旧的派生数据（字符串表）会让快照出现与代码无关的假 diff（本次先遇到 7 个这种假 diff，重新
`analyze` 后归零）。另外快照的 `normalise_line` 会把**所有**十六进制字面量替换成 `0xADDR`
（历史决定：跨 MSVC 版本保持形状稳定），所以常量折叠、case 值这类"数字"变化只能靠人工
review，快照本身不覆盖。

**2026-11-05 复核（历史；当前基线见上一段）**：函数扫描不再把 `call qword ptr [IAT]` 当死路，
notepad **502 → 506** 个函数（新增 4 个此前不可达的调用目标）、结构化 **489（96.6%）**、
覆盖率 **99.6%**、标签 **269**、`__asm` 103、API 标签 **448 → 1 637**；crackme **495** /
**455（91.9%）** / 覆盖率 98.5% / 标签 218 / `__asm` 258；corpus 31、corpus86 32 结构不变。
快照刷新 **6 份**：notepad 2 份内容变化（`sub_140013154` 的栈偏移整体 +8、`sub_140010f48`
补回一个此前丢弃的实参）、4 份新增函数，corpus86 `indirect.c` 补回一个缺失的 `return;`；
五套 `--check` 全绿（notepad **506** + crackme 160 + corpus 31 + corpus86 32 + go 60），
`lint` 在 notepad/crackme/corpus/corpus86 仍 0 findings。上面的 502/487 表格保留为
2026-11-02–04 的历史基线。

**2026-11-07 复核（共享尾块与节点复制之后）**：11-06 的 5 个文本 pass 与 11-07 的循环双出口
节点复制（`copy_linear_chain`）把数字推到当前基线：notepad **494/506（97.6%）**、覆盖率
99.6%、`goto` **435** 处、标签 **258**、`__asm` **104**、`switch` 14、最深嵌套 52（27 个函数
≥8 级）；crackme **460/495（92.9%）**、覆盖率 98.5%、标签 **196**、`__asm` **257**；
corpus 31/31、corpus86 32/32 不变。Go 全样本仍 **2998/3261（91.9%）**、263 个回退
（11-06 收尾报告确认结构率未变）。notepad 的 506 张快照已用当前构建重跑 `--check`，
mismatched 0；notepad/crackme 的 L1+L2 `lint` 实测各 **0 findings**。

`recraft-cli metrics <project>` 一次打印上述全部计数（含 `labels`、`inline asm statements`、`switch statements` 与 `max nesting depth`）。`recraft-cli lint --level l1|l2` 对全部样本做不变量自检：notepad 506（L1+L2 共 1012 份）、crackme 495、corpus 31、corpus86 32 在 2026-11-05 复测 **0 findings**。**2026-11-08 全量复测**：Go 3261 个函数也全量跑了（L1 0 findings，L1+L2 亦 0 findings）；全量 L1 从 **19 分 39 秒**（19.7 分钟）降到 **约 2.7 秒**（渲染改为只读 `SessionView` 快照 + rayon 按函数并行，同时去掉 `DecodeCache` 命中路径的 O(缓存大小) 扫描）。五套 lint 输出（`--json`）逐字节不变；notepad 54.8 s → 8.5 s、crackme 40.5 s → 0.5 s（均为 L1+L2）。
语义覆盖率达到 95% 目标：`push/pop`（栈语义）、`imul`、`cmov`、SSE 子集
（`movd/movdqa`、`paddd/paddq`、`psrldq/pslldq`、`punpck*` 以外的 pack 运算、
`xorps`、`addss/mulss/divss`、`cvttss2si` 等）已进入 IR。剩余 13 条 intrinsic 是
**洗牌/解包类 SIMD**（`pshufd`、`punpcklbw/lwd`）、1 条 16 字节 `movdqa` 内存形、
**间接跳转**（`jmp rcx/rax/r9`）和 **SSE 比较后的未建模标志分支**——语义不可用标量
表达式直译，保留 `__asm` 是设计允许的降级路径。

真实样本 notepad（2026-11-02 数据：重新分析后 502 个函数、**37522 条可达指令**）：覆盖率 **99.5%**
（170 intrinsic）、结构化 **97.0%**（487/502；依次经历 443 函数旧分析状态 49.2% →
62.4%（早退链）→ 77.3%（break/continue）→ 77.7%（do-while）→ 78.7%（复杂循环头兜底）
→ 81.1%（CFG 可达性裁剪）→ 81.5%（共享尾声块复制）→ 84.7%（共享尾部链复制）→
86.1%（`bt`/SF 标志分支与 `setcc` 建模）→ 96.4%（共享/末尾尾部复制与死代码清理）→
97.0%（共享尾部可达 48 行、短路 `||` 合臂与循环头标签）→ 96.8%（跨块标志传播后多出一个
`goto` 回退，换掉了 18 处 `__asm("if (... unmodelled flags) goto ...")`）→ 97.0%
（从扁平回退文本里恢复循环与守卫），已超过 v1 的 70% 目标）；
不作为门禁，仅作为观察指标。剩余 intrinsic 集中在原子指令（`lock xadd`、`lock cmpxchg` 的写入部分）、
`int3` 陷阱与 1 操作数 `imul`。

**会话整体收益（2026-10-31，对比会话开始时的基线二进制，同一 notepad 项目）**：
L2 行数 34 259 → **29 667**（−13.4%）、`goto loc_` 行 1 264 → **452**、`while` 循环
**278** 个（其中 `while (1)` 59）、`do` 循环 **208** 个、`__asm(...)` 行 240 →
**138**、调用实参 setup 行 6 722 → **4 040**、intrinsic 指令 239 → **170**（覆盖率
99.5%）、结构化 487 → **487/502**。
`/GS` 安全 cookie 的 126 处检查及对应序言 setup 已从伪代码中移除（`return
sub_…(cookie)` 变成真实返回值），跨块调用实参补回 99 处（如 `recursive(ecx)`），
`__chkstk` 栈探测（`eax = size; call`）在 6 个函数里移除、29 处跳转到返回标签的
`goto` 折成 `return`。整函数扁平回退改为**只扁平出问题的那个
循环**：10070 行 / 687 处 `goto` 降到 10080 行 / **402** 处，函数其余部分照常结构化
（Go 样本 1779 → **1780/2000**）。指针实参的字段访问 `argN->field_XX` 137 → **266**（121 个函数）；跨块调用实参补回 128 处（空 API 调用 433 → **305**）；`sub rsp, rax` 的帧大小恢复后槽名归一，`var_nXXXX` 2090 → **18**（大函数 1891 → 1）。

**指标口径修正（2026-10-24）**：此前 `measure` 按 `[function.start, end)` 线性扫描，把函数
范围内的对齐填充（`int3`）、跳表数据和不可达空隙也算作指令，导致 notepad 覆盖率被低估、
结构化率被拉低（旧值 108142 指令 / 84.9%）。CFG 构建现在裁剪不可达块（`int3` 从 8547 →
33）并把重叠函数区间夹到下一个函数起点，`measure` 只统计 CFG 内实际可达的指令；其后
又补了 `movups/movdqu/movdqa` 内存形式、`ror/rol`、间接 call / IAT 尾调用、共享尾部链
复制与 `bt`/SF/`setcc` 标志语义。因此 99.5% / 96.8% 是可复现的真实口径。

## 结构化失败的形状（2026-10-31 复核）

> 2026-11-07：notepad 的回退函数已从 15 降到 **12**（crackme 40 → **35**）；下表是 2026-10-31
> 的形状分类，形状本身没有变化。当前最大仍是 `sub_140013154`（371 处 goto / 9767 行）。

剩下的 `goto` 回退有明确的共同原因，不是随机失败：

| 形状 | 说明 | notepad | Go 样本 |
|---|---|---|---|
| 循环第二入口 | 往回跳到循环体中部的标签（重试/清理入口），循环因此有两个入口点，规则 CFG 无法化简成 `while` | 15/15 | 绝大多数（如 `internal/abi.Name.ReadVarint`） |
| 跨层退出 | 内层循环的分支直接跳到外层循环之后 | 少量 | 少量 |
| join 被分支吞掉（2026-11-03 新增） | 一侧分支以 `ret`/`int3`/noreturn 结束，严格后支配分析报 `None`，另一侧分支被当作早退；幸存路径越过 join，另一侧的 fallthrough 变成 `goto` | 15 个回退里 12 个属于此类 | Go 同类（`internal/abi.Name.Name`/`Tag`） |

notepad 的 15 个回退函数已逐个核对：每个都有一处**向后**跳转落在 `if` 分支内部的标签上
（例如 `loc_14000459c:` 之前的 `sub_140003fa0(&var_38);` 会被重试路径再次执行），
即"goto 式重试循环"，不是结构化器的随机失败|

两个样本都只在"循环不是单入口"时回退，其余部分照常结构化（notepad 494/506、
Go 2998/3261 函数无任何 `goto`）。这类形状 IDA 同样常以 `goto` + 标签呈现；
要彻底消除需要在结构器里引入多入口循环的规范化（把第二入口提升为守卫条件），
属于下一步的结构化工作，而不是文本后处理能安全完成的事情。

**join 被吞掉那一类已部分修复**（2026-11-03）：`may_post_dominators` 让终止路径不参与
交集，只要两侧分支在"干净菱形"的 join 上重新汇合就按 if/else 发射。notepad 有 5 个快照
因此变短（`sub_140007924` −19 行、`sub_140007ab4` −17、`sub_140026438` −2），Go 多结构化
5 个函数。**更宽的 join 串联被否决**：它让 crackme `sub_1400030a8` 把同一段尾部复制 5 次、
`sub_14000391c` 生成 `while (1)` 套 `goto`，说明发射器对任意 join 还不够健壮——那条路要
先重写区域发射（region-based emission），不是加门就能修的。

**crackme 的 8 个"单跳转"函数也一样**（2026-11-02 核对）：`sub_140002354`、`sub_140008f70`、
`sub_14000ad14`、`sub_14000c6a8`、`sub_14000ce90`、`sub_14000e4f8`、`sub_14000f184`、`sub_140012f70`——
全部是**向后**跳到标签、标签之后还有真实语句（`continue` 条件、`__asm` 未建模分支或普通记账），
即同一"循环第二入口"形状，没有一个是"跳到函数末尾的 return"这种可直接改写的情形。

**"只剩一处 goto"的函数同样不是文本能修的**（2026-11-02 复核 `sub_14000da7c`，703 行仅 1 处）：
那处 goto 跳到**共享清理尾**（`CoTaskMemFree` 三行）——它在某一 `if` 分支内部，而 goto 来自另一分支深处。
把清理尾复制到跳转点并不能省掉 goto：原路径在清理后会**落到外层 `if` 之外**继续执行，复制后仍缺一次
"跳到那个位置"。因此 14 个"少跳转"函数与那一个 369 处的巨型函数属于同一类问题（区域不闭合），
只是规模不同；文本层已确认无解。



## 剩余的 `__asm` 是什么（2026-11-14 复核，notepad 84 条）

2026-11-14 的 W3 时间盒把三类安全可建模的指令拿出来了（`int 0x29` → `__fastfail`、
`prefetch*` → 带地址的伪调用、`rep stosb` → `memset` + `rdi`/`rcx` 写回、`rdtsc` →
`__rdtsc()`、`mov r64, gs:[disp]` → `__readgsqword`），104 → **84**：

| mnemonic | 条数（2026-11-14） | 为什么仍保留 |
|---|---|---|
| `if (…) goto …` | 22 | 依赖**未建模的标志位**的条件跳转（多数在 371-goto 状态机里） |
| `lock …` | 20 | 原子读改写；C 里没有对应语法，保留原文才诚实 |
| `xchg` | 10 | 原子交换；换寄存器的新值需要 IR 临时量 |
| `jmp rax` | 7 | 间接跳转/tail thunk |
| `div`/`mul`/`idiv` | 13 | `rdx:rax` 双寄存器结果；`div` 的 lift 会让 L1 文本在写 `edx` 后仍按寄存器名读 `eax`（负结果，见待办） |
| `cmov*` | 7 | 标志来源在块外/未建模 |
| `cpuid` | 3 | 四个输出寄存器，需要读叶值并写回四元组 |
| 其它（`mov gs` 已覆盖） | 2 | 系统指令 |

结论：剩下的都是**双输出或原子性**的指令，需要 IR 临时量（或者更完整的标志建模）；
在没有临时量的前提下强行 C 化只会让输出更长且容易错位。

## 伪代码后处理（L1/L2 共用）

结构化发射之后，`structuring.rs` 依次执行一组保守的文本级折叠；每一步都必须保持
**每个 `goto` 都有同名标签**、**花括号平衡**、**条件非空**这三条不变量（corpus 上由
`generated_gotos_always_have_a_label` 与 `generated_output_has_balanced_braces` 断言）；
`recraft-cli lint` 另外还检查**标签唯一**、**签名声明的 `argN` 齐全**、**`loc_` 不出现在
签名之上**、**`case`/`default` 恰好在 `switch` 体内缩进一级**（2026-11-04 新增：文本层挪动
臂/阶梯时最容易把标签留在错的列上）：

| 处理 | 作用 |
|---|---|
| 标签/尾部复制 | 共享尾部、末尾标签、兄弟分支尾部复制为 `if`/直写；最多 48 行、允许内部标签 |
| 死代码裁剪 | `return` 之后按花括号深度整段删除；被外部跳转引用的标签保留 |
| 短路合臂 | 相邻且体相同的终止 `if` 合并为 `if (a \|\| b)` |
| 表达式收拢 | `x = (x + n)` → `x += n`；`r = *(T*)(a); r -= k; *(T*)(a) = r;` → `*(T*)(a) -= k;` |
| 条件清理 | `if (!(x == 0))` → `if (x != 0)`；整条件外层多余括号去掉 |
| 参数传播 | 序言里 `rsi = arg1` 且此后不再赋值时，所有读取改用 `arg1` 并删掉复制 |
| 栈槽/保留寄存器 | 只用于保存/恢复的 callee-saved 槽隐藏；`frame = rsp` 别名按 `rsp` 命名；死栈写删除；序言建立的 `rbp` 帧基址在后续所有块沿用，同一地址不会出现两个名字（`var_18` vs `var_n10`）；**但 `rbp` 只在被证明是帧基址时才算帧**（见下行），把它当普通指针用的函数不做槽名替换 |
| 帧基址判定 | `[rbp±N]` 写成 `var_XX` 的前提是 `rbp` 确实是帧基址（`mov rbp, rsp` 的别名或 `lea` 自栈地址的 `pointer_offsets`）。`rbp` 只是被赋值成别的指针时（`rbp = arg1`、`rbp = [rax+8]`）按指针访问输出：`*(u64*)((rbp + 0x18))`、`lea` 结果写成 `(rbp - 0x80)`。此前"写过 `rbp` 就算重建帧"的启发式会把堆结构字段误标成 `var_18`/`&var_n80`，还会把 `inc rbp` 写成 `rbp = &var_1`（2026-11-04 修正） |
| 调用美化 | IAT 槽解析成 API 名，`rcx/rdx/r8/r9` 渲染为实参，栈地址写成 `&var_XX`；第 5 个及以后的栈实参从调用前的 `[rsp+0x20]`… 写入按槽序追加（只在四个寄存器实参都可见时追加） |
| 句柄命名 | 句柄 API 收到的槽按其类型命名：`hObject`/`hKey`/`hMutex`/`hEvent`/`hModule`/`hFind`/`hMenu`/`himl`/`hstring`/`hwnd`/`hdc`/`hIcon`/`hCursor`/`hHook`；同一槽被多个 API 收到时取最具体的一种 |
| 栈上参数 | x64 无 push 的 `sub rsp, const` 序言下，读 `frame + 0x28` 及以上的槽是调用方压栈的实参，写成 `arg5`/`arg6`…，签名补全并在参数注释里标 `arg5+=stack` |
| 地址常量 | 指向数据的常量写成 `off_<addr>`，等于函数入口的常量写成该函数名（回调指针），匹配字符串字面量的写成字符串；其余保持原样 |
| 全局数据 | 绝对地址的解引用写成带宽度前缀的符号：`*(u64*)(0x140036648)` → `qword_140036648`，`u8/u16/u32/f32/f64/__m128` → `byte_/word_/dword_/flt_/dbl_/xmmword_`；计算地址保留强制转换 |
| void* 字段 | 类型推断为 `void*` 的实参，若某偏移只有一种访问宽度，则 `*(u32*)((arg1 + 0x10))` 写成 `arg1->field_10`；同一偏移出现两种宽度则保留强制转换 |
| 结构实例命名 | 已知 API 填充的结构槽改用具名变量：`&var_30` → `&rect`（`MSG` → `msg`、`POINT` → `pt`），已占用时加数字后缀 |
| 已知结构 | 表驱动：`GetClientRect`/`GetWindowRect` 的 `&var_XX` 参数定型 `RECT`（`left/top/right/bottom`），`GetMessageW`/`PeekMessageW`/`TranslateMessage`/`DispatchMessageW` 定型 `MSG`，`GetCursorPos`/`ClientToScreen`/`ScreenToClient` 定型 `POINT`（`hwnd/message/wParam/lParam/time/pt`）；只改后续成员访问，取地址、整块清零、指针基址保持裸槽名，重复出现不会二次加前缀 |
| 返回类型 | 函数所有出口都是裸 `return;` 时签名写 `void`（结尾是调用语句的保持整型返回，源可能是 `return f();`） |
| 实参溢出槽 | 只被一个实参写一次的槽等同于该实参：读取改名为 `argN` 并删除溢出语句；被多次写入或取地址的槽保留 |
| 常量比较 | 为一次比较而载入寄存器的常量搬进条件（`if (arg2 > 0x111)`）；**32 位写的零扩展也算**：`r9d = 0; … (r9 + 2)`、`var_38 &= rbx`（`ebx = 0`）都能折叠，负数字面量除外（`eax = -1` 留下的是 `0xffffffff`）。扫描在"寄存器被写"处停止、跳过不能接受常量的读（`r9d = (rax - 5)`），因此折叠不会因为中间有一条不可折的读而放弃；比较自身仍要留有操作数（`/* signed */` 是注释，纯 `if (eax >= 0)` 保留寄存器形式，不制造常量条件）。赋值只在"任何拼写被读之前先被完整覆盖"时删除，`al = 0` 这种窄写保留上部位、后面的 `r9` 读保留整个赋值 |
| 复合赋值 | `x = (x + y);` → `x += y;`（`|`/`&`/`^`/`+`/`-`/`*`/`/`/`<<`/`>>` 都支持），左侧可以是寄存器/槽/全局，也可以是 `*(u64*)(rax)`、`arg1->field_0` 这类内存位置——后者要求右侧不含调用（否则地址会被多求值一次）；`x = (x + -0x30)` 折成 `x -= 0x30`，`x = (x \| -1)` 折成 `x = -1` |
| 常量存储 | 经寄存器写出的常量折进存储：`esi = 0x78; var_20 = esi` → `var_20 = 0x78`、`rax = -1; qword_X = rax` → `qword_X = -1`、`eax = 0; rbx = rax` → `rbx = 0`；只在写本身是 32/64 位时折叠——窄写（`var_20 = dil`、`var_4c0 = r13w`）保留宽度线索，`xmm0 = 0; xmmword_X = xmm0` 保留整块清零的形状 |
| 空语句清理 | `x = x;`、空体 `if (...) { }`、空 `} else { }`（直接闭合 if）、无人跳转且只引出 `}` 的标签一律删除；`void` 函数末尾那条 `return;` 在 **L2** 视图里省掉（L1 保留显式尾声，快照基线不动） |
| 直调实参 | 实参是参数寄存器本身时（`edx = 0; f(a, rdx)`）改用该寄存器当时的值；只有常量/栈槽/`&var` 这类可重复求值的值才替换，内存读取或算术表达式保留寄存器名 |
| 跨块直调 | 实参在别的块里建立的直调记录不到实参：用同函数内同目标最宽的兄弟调用给出个数，打印对应个数的寄存器占位（超过 4 个的不处理，栈上实参位置无法只凭寄存器名确定） |
| 尾跳 | 目标越过函数末尾的跳转渲染为 `return sub_xxx(实参);`：紧邻跳转上方的 `rcx/rdx/r8/r9` 赋值按 ABI 顺序取作实参，数量以 callee 已恢复的实参个数为上限（未知时只取 `rcx`）；摘不到的仍写 `return sub_xxx();` |
| 返回值 | `eax = expr; return;` → `return expr;`；`eax += x; return;` → `return (eax + x);`；只计算到寄存器、没有相邻赋值的值返回路径写成 `return eax;`/`return rax;`（`void` 保持裸 `return;`）；紧邻的单次使用临时量并入返回表达式（`eax = a; eax += b;` → `return (a + b);`）；比例 1 的乘除（`*(arg2 * 1)`）去掉 |
| 跳表派发 | `switch` 前编译器生成的派发语句（表加载、`__asm("jmp rcx")`）被 `switch` 取代；仅当这段语句全是寄存器运算且以间接跳转结尾时删除，含调用/内存写入的块保持原样 |
| 循环收敛 | 唯一出口是 `if (cond) break;` 的 `while (1)`：测试在循环体开头时写回 `while (!cond)`，在末尾时改写为 `do { ... } while (!cond)`；体内有 `continue` 时保持原样（`continue` 会先到达闩锁，改条件会跳过原语义） |
| else-if 合并 | `} else { if (cond) { ... } }` 在 else 分支只有这一条语句时折叠为 `} else if (cond) { ... }`，分支体整体左移一级 |
| else 展平 | then 分支以 `return`/`break`/`continue`/`goto` 结尾时去掉冗余 `else`，else 分支体左移一级（早退风格） |
| 派发阶梯 | 编译器把稀疏 `switch` 降成 `sub`/`je` 阶梯（`ebx -= 2; if (ebx == 0) { … } else { ebx -= 0xe; … }`，寄存器里是"累计余数"）时，重建为 `switch (ebx)`：case 值 = 累计减法之和，末尾的 `else if (ebx != K)` / `else if (ebx == K)` 分别重建为"最后一个 case + default"和"最后一个 case（无 default）"；阶梯被**展平**（上一臂以 `goto` 结束、下一层写成后续语句而不是 `else` 臂）时同样识别。只有当 case 体或 switch 之后的代码还读该寄存器时才在每个 case 开头补回 `ebx -= <累计>;`，否则保持干净。含顶层 `break`（会改绑到 switch）的阶梯、default 臂后面还有 `else if` 的长链（尾部语句不属于单一 case，kernel32 `sub_180036084` 即此类）都不转换；`continue`/`return`/`goto` 安全 |
| 栈槽地址 | `lea` 得到的栈槽地址写成 `&var_XX`（`rsp` 或真帧基址 `rbp`）；裸 `[rsp]`/`[rbp]` 槽写成 `var_0`；非帧基址的 `rbp` 只输出指针运算 |
| 单行条件 | 单行 `if (cond) break/continue/return/goto;` 去掉生成器加的多余括号 |
| 死寄存器写 | 直线段内下一次出现即被同基址 32/64 位完整重写时删除该写（调用/分支/标签/汇编中止扫描，重写语句自身读该寄存器则保留），并删除全函数再无提及的寄存器写（`rax` 与实参寄存器除外） |
| 临时折叠 | 只喂一条存储或一条返回的临时量并入目标语句：`*(u32*)(a) = ecx` ← `ecx = ...`、`var_8 = ecx` ← `ecx = 0`、`return ebx` ← `ebx = ...`；寄存器在之后仍被读取时保留拷贝 |
| 进位掩码 | `sbb x, x` 提升为 `x = cond ? -1 : 0`，其消费者折成 `x = (cond ? 1 : 0)` 或 `x = (cond ? y : 0)` |
| 标志跨块 | 条件跳转后的下一个测试复用前驱块里纯 `cmp`/`test`/`bt`（在本块表达式域重建），`cmpxchg` 也记录它执行的比较 |
| 边界 setup | `while (1)` 体首的不变量 setup（栈槽地址/常量）在体内无调用、汇编、重写时提到循环之前，使其 `break` 收敛成真实循环条件 |
| 指针字段 | 指针型实参的字段访问写成 `argN->field_XX`：块内的复制（`r14 = arg4`）以及跨块仍然保持的参数副本（CFG 上的 must-alias 交集）；仅当访问宽度等于指针元素宽度时使用，否则保留显式转型以保住位宽 |
| 帧别名 | `mov rbp, rsp` 只提供槽命名别名，不打印 `frame = rsp;`（簿记照常运行，`var_nXX`/`frame_XX` 命名不变）；末尾再删掉无人再引用的 `X = &var_N;` 序言 |
| 安全 cookie | MSVC `/GS`：序言里全局值与 `rsp` 混合后存入槽位的 setup、以及每个返回路径上 `槽位 ^ rsp` 的检查调用都移除（按形状识别，不假设 API 名）；检查后的 `return` 露出真实返回值，setup 在无人读取时一并删除 |
| 栈探测 | MSVC `__chkstk`：`eax = 帧大小; call __chkstk;` 整体移除（callee 形状：`sub rsp, imm` 后 6 条内出现 `mov [rsp], r10/r11`），帧建立前只触碰保护页，无源码语义 |
| 跨块实参 | 调用与寄存器实参 setup 被基本块边界分开（跳转目标成为 leader）时，从调用上方直线段恢复 `rcx/rdx/r8/r9`（遇标签、花括号、调用即停；栈尾复制出的每个副本按各自的上下文恢复）；只有已知非空实参个数的 callee 用整段恢复，其余直接 `sub_*` 调用要求 rcx 写在紧邻上一行；x86 不做（实参在栈上）。IAT 调用的实参个数取自常见 Win32 签名表（66 个 API）：已知个数时按个数打印，未解析到的槽用 ABI 寄存器名占位，0 参数 API 不打印实参；表里没有的仍按寄存器建立规则决定。IAT 调用另有跨块传播：实参寄存器里的值按 CFG must 分析带到后续块，值随带它读取的寄存器集合，任一寄存器在中途被重写即失效 |
| 平凡返回标签 | 块体只是返回值的标签：`goto loc_X;` 折成 `return <value>;`、`if (cond) goto loc_X;` 折成 `if (cond) return <value>;`，标签无引用后消失 |
| 短跳转守卫 | 前向 `if (cond) goto L;` 且跳过的区域 ≤64 行、花括号自平衡、不含绑定的 `break`/`continue` 时折成 `if (!cond) { ... }`；更长的跳转保留（把几百行缩进进去反而不可读） |
| 回边成环 | 区域末尾跳回自身标签的写成 `do { ... } while (cond);`（无条件回边的 `do { } while (1);` 再规范成 `while (1) { }`）；区域含 `break`/`continue` 时保留跳转，避免绑定到新引入的循环 |
| 局部扁平 | 内层循环的出口跳出最外层循环体时，只把**最外层那个循环**整体按标签发射（每个块 `loc_`、每条边 `goto`），函数其余部分照常结构化；此前是整函数扁平回退 |

这些处理是**纯文本**的，因此只做能由文本证明安全的变换（例如参数传播要求复制位于
任何分支之前的直线序言、寄存器为 callee-saved 且全函数只写一次）。不满足条件的
情况保留原始 `goto`——这是设计允许的降级路径，而不是质量缺陷。

## 畸形输入回归（DESIGN §11 的离线 fuzz 替代）

`crates/recraft-format/tests/malformed.rs` 用确定性 xorshift PRNG 覆盖三类输入，要求
加载与所有公开访问器**不 panic**（加载失败可以，崩溃不行）：

| 用例 | 规模 |
|---|---|
| 随机字节 blob | 500 例（长度 1–4096，含完整随机头） |
| 真实 notepad.exe 随机截断 | 400 例 + DOS/NT 头边界定点截断 |
| 头部/节表字节突变 | 400 例（DOS/NT 头与节表区，1–4 个 bit flip） |

加载成功的畸形镜像还会遍历 `segment_containing`/`rva_to_file_offset`/节权限/导入/导出/
TLS/pdata 访问器。CI 的 `cargo test --workspace` 会自动执行（约 0.06 s）。真实
`cargo-fuzz` 需要 nightly，当前环境未启用，作为发布前的可选补充。

## golden 快照

- 目录（合计 **919** 个函数）：`tests/golden/corpus/`（x64 语料，31）、`tests/golden/corpus86/`
  （32 位语料，32）、`tests/golden/elf/`（Linux ELF 语料，**52**，gcc `-O2` 编出的
  `libcorpus.so`）、`tests/golden/elf32/`（同一语料的 `-m32` 构建，**55**，覆盖 ELF32 加载与
  i386 PLT/栈参数路径）、`tests/golden/elf-cpp/`（Itanium C++ 名字与重载，**23**，g++ 编出的
  `libcorpus-cpp.so`）、`tests/golden/notepad/`（notepad **全部 506 个函数**，含 45 KB 的多入口循环参考函数）、
  `tests/golden/crackme/`（前 160，`--limit 160`）、`tests/golden/go/`（Go 前 60，`--limit 60`，含 `internal/abi.Name.ReadVarint` 这一参考例；
  Go 的符号名带 `/`、`:`、`(` 等字符，文件名会做清洗并把过长的名字截到 80 字符）。每个函数
  一个 `.c` 文件，**按符号名命名**（插入新函数不会重排已有文件；重名函数追加地址后缀）。
  32 位快照的 L1 文本按设计保留原始形态（`eax = var_4;`，对应 x64 的
  `eax = (rcx + rdx);`），参数名与 ABI 类型属于 L2。Rust 语料（`libcorpus-rust.so`）刻意
  **不设快照**：rustc 版本漂移会让文本快照失去可比性，改用 metrics/lint 与名称断言（见上）。

- 真实样本：`corpus/real/crackme/` 只提交 `src/crackme.c` 与两个构建脚本。`build.ps1` 用 MSVC
  重建出与 `docs/cases/crackme_win_x64.md` 记录的 SHA-256 一致的 PE（`/Brepro`，逐字节相同），
  并产出 `crackme.map` 供 `eval --map` 使用；快照沿用 `tests/golden/crackme/`（160，`--limit 160`），
  只有工具链漂移、重建产物与钉住的二进制不同时，才用 `build.ps1 -Snapshots` 写入
  `tests/golden/crackme-real/`，测试随之改用它。`build-linux.sh` 把同一份源码编成 gcc `-O2`
  的动态 PIE（保留 `.symtab`，ELF CI 任务会先构建它）；ELF 镜像含宿主 `crt1.o`/glibc 启动代码，
  所以不提交快照，`--snapshots` 生成的 `tests/golden/crackme-elf/` 只作本地校验。
  两个门禁都叫 `cargo test -p recraft-decompile --lib real_crackme`：PE 版 lint 前 160 个函数
  （L1+L2）并对比 160 份 golden，ELF 版全量 lint 并断言结构化率 >80%、覆盖率 >90%。
  PE 部分未接入 CI（windows-latest 的 MSVC 版本会让快照抖动），ELF 部分在 Linux 任务里随构建
  自动执行。两者在构建产物缺失时都用提前 `return` 跳过，测试仍显示 `ok`；`--nocapture`
  会打印 `skipping:` 与需要运行的构建命令。

- 内容：**归一化后的 L1 文本**——`0x...` 地址与 `loc_...` 标签替换为 `0xADDR` /
  `loc_ADDR`，因此重建/换基址不会误报；语句与结构形状仍参与 diff。
- 更新流程：改动反编译器后运行 `recraft-cli golden <corpus-project> --dir tests/golden/corpus`，
  **人工 review `git diff tests/golden/corpus`**，确认变化符合预期后提交。
 已提交快照合计 **919** 个函数（notepad **506（全部函数）**、crackme 160、corpus 31、corpus86 32、go 60、elf 52、elf32 55、elf-cpp 23），
  全部通过 `--check`；配合 `recraft-cli lint` 与 `recraft-cli metrics` 构成三层回归。
- CI 策略：windows-latest 的 MSVC 版本与本地可能不同，直接对比仓库快照会抖动；
  CI 先写入临时目录再 `--check` 做**确定性/归一化回环**校验。仓库快照用于本地与
  review 时的真实回归。M3 引入固定 toolchain 容器后改为直接对比提交的快照。

## ELF crackme 对照（2026-11-14）

`corpus/build/real/crackme-linux/crackme.elf`（gcc `-O2`、栈保护、保留 `.symtab`）与 Windows
版同源，用来量 ELF 前端的反编译效果：

| 指标 | Windows（MSVC） | ELF（gcc -O2） |
|---|---|---|
| 函数 | 495 | 24 |
| 覆盖率 | 92.9% | 97.5% |
| 结构化 | 460/495（92.9%） | 23/24（95.8%） |
| `main` | 1 处 `goto`（12 块） | 5 处 `goto`（19 块） |

这次修好的两处编译器簿记（都不改 L1 的语句形状，因此 919 份 golden 零 diff）：

- **字面量内联**：GCC 把一个字符串地址存在寄存器里复用，L2 曾输出
  `v5 = "===="; v6 = v5; puts(v6);`。`variables::inline_literal_locals` 把“只被赋值为字符串字面量”
  的局部量在使用点展开并删掉声明，`main` 现在是 `strpbrk(&var_0, "\r\n")` 与
  `__printf_chk(2, "Enter flag: ")`；出现 `&vN`、二次赋值或 `vN++` 时保留变量。
- **栈保护簿记**：入口的 `mov rax, fs:[0x28]` + 槽保存，与每个出口的“重装 / 相减 / 条件跳转”三行，
  都是编译器簿记。`structuring::hide_stack_guard` 只在“该栈槽除这套 idiom 外没有别的读者”时整组
  隐藏，返回值因此重新折叠成 `return 0;`，不再出现 `return eax;`。

仍存在的差距（都属于多入口循环，见 `docs/NEXT.md` §1，由 W3 处理）：

- `loc_12b0`（legacy flag 比较）被放进内层 `while`，块序与源码相反；该路径因此折叠出
  `return (uint32)v14;` 这一误导性返回值，`puts` 的返回值也与循环计数共用 `v14`。
- 入口 `ebp = 3` 之后 `sub ebp, 1` 在 L1 里被印成 `ebp = &var_n1`（帧基址判定把这个计数器当成
  帧指针；L2 已折回 `v4 -= 1`）。
- `main` 曾保留 `// L2 structure recovery (19 blocks, 5 goto)` 头；该内部横幅现已从正文移除，
  结构是否收敛由正文的 `goto loc_` 与 `metrics` 反映。

回归：`quality::tests::the_real_crackme_elf_main_reads_like_its_source` 钉住字面量内联、栈保护隐藏、
`return 0` 与“没有 `return eax;`”；另有 `structuring` 的两个单测分别覆盖隐藏与“槽有别的读者时不隐藏”。
L1 快照仍按上面的口径不提交（含 glibc 启动代码，随工具链漂移）。
