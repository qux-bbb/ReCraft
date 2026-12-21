# 反编译质量优化：后向调用、L2 原型与可读性（2026-12-21）

范围：针对 `crackme_win_x64.exe` 与 IDA 对比中暴露的差距，优先落地确定性、可回归的几项：
补回后向直接调用目标、过滤填充函数、恢复常用 CRT 原型/变参签名、把局部字节数组渲染成
下标，并让 lint 显示 L2 里的裸寄存器提醒。未改版本号，也未重新打包。

## 1. 分析：后向直接调用不再丢失函数

`analyze` 扫描到 `leaving` 边时，旧的 `target <= start` 过滤同时挡住了后向尾跳转和
**后向直接 `call`**。静态 CRT 会把小助手放在调用者前面（例如 printf 包装器调用的
8 字节 `sub_140001000`），后者此前没有进入函数表，调用点只能按未知目标处理。

修复后只有非直接调用边继续执行后向过滤；直接调用目标即使地址低于调用者也会被登记。
同时，非调用边如果落在函数区间末尾后的对齐填充（`int3`/`nop`）上，不再被当成新函数。
这两项让旧样本中的填充幽灵函数消失、真实 callee 补回。

| 样本 | 函数数（改前→改后） | 说明 |
|---|---:|---|
| crackme 静态 CRT 样本 | 495 → **518** | 与 IDA 的共同起始地址从 489 升到 **516**（IDA 530） |
| notepad.exe | 506 → **518** | 去掉一个空的 `int3` 幽灵函数，补入 13 个真实函数 |
| corpus x64 / x86 | 31 / 32（不变） | 前后快照一致 |
| Go（当前 `.tmp/go.rcraft`） | 3170 | 前 60 快照中 4 个新函数替代 4 个旧函数，0 mismatch |

新增/更新的 crackme golden：

- 9 个新增函数快照：`sub_140001000`、`sub_140001754`、`sub_140001794`、
  `sub_140001f3c`、`sub_140001ffc`、`sub_140002c64`、`sub_1400045f0`、
  `sub_1400045fc`、`sub_140005c74`。
- 3 个已有函数因 callee 被找到而恢复实参，删掉手工搬运寄存器的 setup 行：
  `sub_140003ec4`、`sub_140004050`、`sub_140004a60`。
- notepad 更新 8 个调用的实参并新增 13 个真实函数；一个旧的空 `sub_1400019b0`
  （反汇编为 `int3` 填充）被删除。

crackme 分析结果：518 个函数、24418 条指令、43 个内置签名命名；`metrics` 为
结构化 **485/518（93.6%）**、覆盖率 **98.6%**、goto fallback 33、inline asm 251、switch 6。
语义覆盖率与改前持平（98.6%），函数数增加主要来自真实 CRT 助手；33 个结构回退未变化。

## 2. L2：CRT 原型、变参签名与数组下标

### 2.1 内置原型与 `...`

内置签名此前只给函数名，L2 仍按机器证据猜返回/参数类型。现在 `recover_l2` 对已由
内置签名/用户命名的常见 CRT 函数套用稳定的 C 原型（仅用于**被反编译函数自身的签名**，
调用点仍走用户原型表和格式串实参计数，避免截断 `printf("%d", x)` 的变参实参）。

覆盖的例子：`printf`/`wprintf`、`puts`、`fgets`、`fflush`、`fclose`、`strpbrk`、
`strchr`/`strrchr`、`strcmp`、`strlen`、`memcpy`/`memmove`、`memset`、`malloc`、
`calloc`、`free`、`qsort`、`abort`、`exit`、`atexit`、`_onexit`、
`__acrt_iob_func`、`strcpy_s`、`strncpy_s`。

变参判断继续使用入口四条参数寄存器写入 home area 的机器证据；`L2Info` 新增
`variadic`，签名末尾拼接 `...`。crackme 的 printf 包装器从
`int64 printf(int64 arg1, int64 arg2, int64 arg3, int64 arg4)` 变为：

```c
int32 printf(char* format, ...) {
```

这仍不是完整的 `va_start`/`va_list` 建模（包装器体内仍是局部栈槽搬运），但固定参数
个数、名称和类型已经与真实 C 原型一致。

### 2.2 字节数组下标

在栈槽声明已证明某槽是局部字节数组后，把打印器生成的
`*(u8*)(&var_20 + i)` 规范成 `var_20[i]`（只精确改写这种形状，不猜更复杂的地址运算）。
crackme 校验环现在写作：

```c
v13 = var_20[v11];
v13 ^= byte_140018368[v12];
v13 += (uint8)v11;
if (v13 != byte_1400183a0[v10]) goto loc_140001130;
```

## 3. lint：裸寄存器进入 L2 时给出 advisory 警告

L2 的 `strpbrk` 等 SIMD/CRT 函数仍会在 C 表达式里出现 `eax`、`r10`、`r9d`、`dil`
等未声明寄存器名；旧 `lint` 只检查结构不变量，因此仍报 0 findings。

现在 `lint` 在检查 L2（`--level l2` 或默认 `both`）时额外报告
`raw register identifier`：逐行指出夹在 C 代码里（排除注释、字符串、`__asm("...")`
实参和普通标识符）的 x86-64 寄存器。它们是 **warnings**，`findings` 和退出码语义保持不变；
`--json` 增加 `warnings`、`warning_affected`、`warning_rules`、`warning_items`。

| 样本（L2 + L1） | invariant findings | raw register warning 行/函数 |
|---|---:|---:|
| crackme | 0 | 285 / 46 |
| notepad | 0 | 101 / 25 |
| corpus x64 | 0 | 39 / 2 |
| corpus x86 | 0 | 32 / 2 |
| Go 当前工程 | 0 | 6645 / 2027（Go ABI 仍大量保留寄存器，提醒为 advisory） |

这是后续变量恢复/结构化工作的可观测入口：修复一个函数的裸寄存器，应当同时让 warning
下降；不再用“全局覆盖率 98.6%”掩盖集中在少数困难函数里的问题。

## 4. 验证

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- `cargo build -p recraft-ui -p recraft-cli`
- `recraft-cli lint`：crackme / notepad / corpus / corpus86 / Go 全部 0 invariant findings，
  warnings 按上表显示
- `recraft-cli golden --check`：crackme 160、notepad **518**、corpus 31、corpus86 32、
  Go 60 全部 `missing: 0 / mismatched: 0`；原八套口径由 919 增至 **931** 份，连同
  aarch64 32 份目录共 **963** 份，crate 测试全部通过
- `recraft-cli metrics`：crackme 485/518（93.6%）结构化、98.6% 覆盖率；notepad 510/518
  （98.5%）结构化、99.7% 覆盖率；corpus 31/31、corpus86 32/32

## 5. 仍未解决（诚实边界）

- `main` 的内层失败跳到外层错误块的单个 `goto` 仍在（结构性跨层退出，未用文本 hack 处理）。
- `strpbrk` 的 91 个 goto、12 处 `__asm` 与 47 路 `switch(index)` 兜底仍在；SIMD 洗牌/解包
  intrinsics 与静态 CRT 模式识别是下一步大头。
- 裸寄存器 warning 目前是 advisory；本次没有把所有 46 个 crackme 函数的寄存器泄漏清零。
- 内置原型只覆盖稳定名称的函数；函数发现仍保留 pdata 拆分出的合法 `ret` 尾部片段
  （例如 `sub_140002110`，IDA 把它并入父函数），属于边界策略差异而非填充幽灵。

## 6. 2026-12-22 凌晨续作：跨层退出、变参、类型与 SIMD

上一节是第一阶段快照。本阶段在不改版本号、不动分析器的前提下继续优化 L2 可读性，
并保持每条改动有单测、真实样本断言与 warning ratchet。

### 6.1 类型化与变参

- **指针返回类型**（`e11f546`）：`char*`、`wchar_t*`、`int32*`、`int64*`、`void*` 不再
  统一写成 `int64`；`strpbrk`/`strchr`/`fgets`/`memcpy` 的返回类型和 `printf` 首参
  现在与 C 原型一致，机器返回值仍映射到 `rax`。
- **`va_list`/`va_start` 与包装器死局部清理**（`8710e5c`、`3bbbf33`）：仅对能证明封闭形状的 MSVC x64 变参包装器
  （固定参数写相邻 home slot、取该 slot 地址作为游标、只把游标指针用于初始化变参
  调用）移除编译器搬运；在识别出的包装器内再传播只读一次的纯局部拷贝、删除无读取的
  纯常量/标识符赋值并清理无引用声明，输出：

  ```c
  int32 printf(char* format, ...) {
      uint64 v3; uint64 v5;
      va_list ap;
      va_start(ap, format);
      v3 = __acrt_iob_func(1);
      v5 = sub_140001000();
      return sub_140006e08(*(u64*)(v5), v3, format, 0, ap);
  }
  ```

  指针逃逸或 home slot 被复用的函数保持原样；清理只作用于已识别的包装器，不移动含
  调用/内存访问的 RHS（正负单测与真实 L2 回归）。
- **`FILE*` 与 `size_t`**（`385aba8`、`2b12483`）：原型解析器新增 `FilePtr` / `SizeT`，
  `fgets`/`fflush`/`fclose`/`__acrt_iob_func` 等显示 `FILE*`，扩充 `fopen`/`fread`/
  `fwrite`/`fputs`/`fgetc` 等签名；`strlen` 返回 `size_t`，`memcpy` 第三参和
  `malloc`/`calloc`/`qsort` 的计数为 `size_t`。

### 6.2 `main` 的跨层失败 `goto`

`5e1ccb5` 增加窄域规范化 `fold_loop_early_exit_to_flag`：对 `do { … if (cond) goto L;
… } while (...);` 且 `L` 位于循环外层、循环正常退出后先经过一段成功尾、且循环体没有
既有 `break` 的形状，插入新局部 flag，条件分支设 flag 并 `break`，正常退出尾由
`if (flag == 0)` 保护，删除不再被引用的标签。`main` 现在为：

```c
v14 = 0;
do {
    ...
    if (v13 != byte_1400183a0[v10]) {
        v14 = 1;
        break;
    }
    v10 += 1;
} while (v10 < 0x20);
if (v14 == 0) {
    puts("[+] Correct! Nice reversing.");
    return 0;
}
```

crackme 结构化 **485→486/518（93.8%）**、goto fallback **33→32**、labels **182→181**；
`main` L1 golden 刷新，其余四套（第二阶段当时检查的 notepad/corpus/corpus86/go）
golden 无差异。多个 goto 共享目标或已有 `break` 的循环仍保守回退。

### 6.3 裸寄存器泄漏：asm 副作用与类型恢复

- **向量 asm 输出**（`274fe52`）：`vmovdqu`/`pcmpeqb`/`pmovmskb`/`pcmpistri` 等不再被
  未知指令分支当成清空全部 GPR；向量指令只写其 GPR 目的操作数，地址基址与掩码读入
  保持只读。crackme raw-register warnings **285→167 行/46 函数**，`strpbrk` 28→6，
  `strrchr` 22→6，`memcpy` 18→1，`sub_140013fa0` 23→3。
- **`rep` 字符串指令与通用操作数**（`97bd7ab`、`8388625`）：剥离
  `lock/rep/repe/repne/repz/repnz` 前缀后按 `stos/movs/lods/scas/cmps` 族建模；`mov`/
  `movzx`/`imul`/`cmov` 只写寄存器目的操作数，`xchg`/`xadd` 写所有纯寄存器操作数而非
  内存地址基址，`setcc` 只写目的寄存器。ratchet 降至 **162 行/45 函数 → 160 行/44
  函数**。其中 `xchg [rcx+0x14], eax` 正确暴露 `return eax` 边界，`sub_140013bb8`
  新增 1 行 warning 是修正后的真实寄存器输出，不是回退。
- **SSE intrinsic 降级与数据流保护**（`c9bc862`、`466fd18`）：在 L2 值恢复前，将无额外
  副作用且源操作数为 XMM 寄存器或纯单 GPR 地址内存（如 `[rax]` → `*(__m128*)(rax)`）的
  `pcmpeqb/pcmpeqw/pcmpeqd`、`pcmpgt*`、`pmovmskb`、`pshufd`/
  `pshuflw`/`pshufhw`、`punpck*`、`por/pand/pxor`、`orps/andps/xorps`、`psll/psrl/psra`
  与部分 VEX 三操作数形式改写为 `_mm_*` 赋值，例如：

  ```c
  v12 = _mm_cmpeq_epi8(v10, v9);
  v13 = (uint32)(_mm_movemask_epi8(v12));
  ...
  v9 = _mm_or_ps(v9, v14);
  ```

  `strpbrk` 现在是 `_mm_cmpeq_epi8`/`_mm_movemask_epi8`/`_mm_or_ps`/
  `_mm_unpacklo_epi8`/`_mm_shuffle_epi32`，`strrchr` 为 `_mm_shufflelo_epi16`/
  `_mm_shuffle_epi32`/`_mm_cmpeq_epi8`/`_mm_movemask_epi8`。未降级 asm 写入的 XMM 目的
  寄存器会被标记为污染：只有其后被普通建模赋值覆盖时，才允许再次降级读取者，避免把
  `pmovmskb` 错误绑定到 asm 之前的变量（`sub_14000b0e0` 首循环因此正确呈现
  `v20 = _mm_cmpeq_epi8(v19, *(__m128*)(v15)); v21 = _mm_movemask_epi8(v20);`）。
  段寄存器/非纯 GPR 寻址内存、YMM/ZMM、flag-setting `pcmpistri` 与间接跳转保持 `__asm`。该步 crackme ratchet **160→148 行、
  44→42 函数**，`strrchr` 6→0、`strchr` 1→0、`strpbrk` 6→3；corpus/corpus86 裸寄存器
  warnings 从 39/2、32/2 均降到 **0/0**。L1 仍保留原始 asm 形态，golden 不因该降级而变。
- **return 尾复制保留 switch case 标签**（`9b321eb`）：`fold_return_tail_labels` 与
  `fold_last_label_tails` 原先会把 `case N: goto loc_tail;` 整行替换成尾语句，丢掉
  `case N:` 前缀；该臂的语句于是落在 switch 作用域，对应跳表项既不执行尾也破坏
  L2 变量恢复。两处现在都经 `append_tail_after_jump` 保留前缀并把多行尾包成
  `case N: { … }` 块。`strpbrk` 的 case 30/46 恢复为 `v33 = 0; return sub_140006f30();`
  与 `v34 = 0; return v6;`，最后 3 条 XMM/r8 warning 清零；`memcpy` 两个 YMM 收尾的
  `return rax` 因 case 正常进入变量恢复而显式出现（真实机器边界）。ratchet 再降到
  **146 行 / 41 函数**；`tests/golden/crackme/strpbrk.c` 同步修复，其余 golden 无差异。
- **扩展 SIMD 内存寻址与标量/FMA intrinsic 降级**（`9de1223`）：地址解析支持纯 GPR
  的 `base + index*scale + disp` 与绝对地址（拒绝段寄存器/非 GPR 处理）；新增 XMM
  `movaps/movapd/movups/movupd/movdqa/movdqu` 搬移/load/store、`vmovq` 抽取、
  `vpsll/vpsrl/vpsra` 立即数移位、`cvtdq2pd/vcvtdq2pd`、标量 `sd/ss` 算术及
  FMA132/213/231、FMSUB/FNMADD/FNMSUB 映射。VEX 三操作数覆盖目的寄存器不读取旧值，
  因而可安全清除被未降级 asm 污染的旧目的值。`sub_140013fa0` 的 **64→15** 处内联 asm
  （只剩 `comisd` 标志比较与条件跳转），读作 `_mm_cvtepi32_pd`/`_mm_srli_epi64`/
  `_mm_sub_sd`/`_mm_mul_sd`/`_mm_fmadd_sd`/`_mm_fmsub_sd`/`_mm_add_sd` 等；其最后
  3 条裸寄存器 warning 清零，ratchet 再降到 **143 行 / 40 函数**。仅有 L2 变化，L1 golden 不变。
- **删除顶层 `return` 后的不可达尾部**（`d1ac180`、`d98e010`）：在结构化/局部克隆方案
  最终选定后运行窄域清理，只删顶层无条件 `return` 之后、没有 live-prefix `goto` 指向
  且不会拆开仍被跳入的外层循环块的完整括号平衡区域。停在被 live 代码引用的首个标签，
  并拒绝删除仍被保留代码引用的标签或跨块前缀；随后刷新 L2 header 的 `goto` 计数。
  清理放在方案选择之后，避免移除尾部影响常量折叠和 `fold_dispatch_ladders` 的选择
  （`sub_140010f48` 的 switch 布局保持不变）。实测 crackme raw-register advisory
  **143 行/40 函数→81 行/32 函数**，结构化 **486→488/518（94.2%）**、fallback
  32→30；notepad **101/25→68/23**，`sub_140012f3c` 13→0、`sub_140011af8` 7→0、
  `sub_140013154` 42→29；Go 结构化 1803→1807/2000（90.3%），advisory
  6345/2018→6049/2014。新增 4 个安全单测并刷新 5 份 L1 golden（仅移除确实不可达的
  尾部，未改变常量折叠或 switch 形态）。
- **宽整数乘除 asm 降级为显式半结果**（`522c141`）：typed L2 在变量恢复前把单操作数
  `mul`/`imul` 的 32/64 位纯寄存器形式改写为高/低半赋值（64 位高位用 `__umulh`/
  `__mulh`）；32 位 `div`/`idiv` 在除数不是 `edx` 且当前块可见 `EDX/RDX` 初始化时，
  拆成被除数、余数和商的显式表达式。没有可见初始化（如 `sub_1400081ac` 的
  `div ecx`）或内存/64 位除法、多操作数 `imul` 继续保留 `__asm`。`asm_effects`
  同时补记 `rax`（以及除法的 `rdx`）隐式读，防止设置赋值被误删。
  实测 crackme raw-register advisory **81/32→66/28**、notepad **68/23→60/18**、
  Go **6049/2014→5975/1999**；结构化与覆盖率不变，L1 golden 不变。新增寄存器宽乘除、
  缺 `EDX` 初始化的保守保护与隐式读单测；ratchet 降至 **66 行 / 28 函数**。
- **简单内存原子操作降为 interlocked intrinsic**（`45ec5ab`）：32/64 位纯寄存器源、
  纯 GPR 或绝对地址的 `lock cmpxchg`/`xchg` 改写为 `_InterlockedCompareExchange[64]` /
  `_InterlockedExchange[64]`；8 位、纯寄存器形式、复杂地址与 `cmpxchg8b/16b` 保守
  保留 `__asm`。`asm_effects` 同时补全隐式读：`cmpxchg` 读 `rax`、`cpuid` 读
  `rax/rcx`、`xgetbv` 读 `rcx`，使输入寄存器设置进入 L2 数据流。
  实测 crackme raw-register advisory **66/28→62/24**、notepad **60/18→39/9**、
  Go **5975/1999→5920/1979**；结构化/覆盖率和八套 golden 935 份通过不变。
  新增原子 intrinsic 降级单测并扩展隐式读单测；ratchet 降至 **62 行 / 24 函数**。
- **MXCSR 存取降为 SSE 控制 intrinsic**（`18901a8`）：typed L2 恢复变量前把
  `stmxcsr [rsp+disp]` 映射为 `var_disp = _mm_getcsr()`；栈槽声明后、用户/帧重命名前
  把 `ldmxcsr [rsp+disp]` 改写为 `_mm_setcsr(var_disp)`。加载放在变量恢复后，避免把
  无返回值的写入错误呈现在返回值链上；`asm_effects` 明确这两条指令不写 GPR。
  实测 crackme raw-register advisory **62/24→53/18**（`sub_1400146a0`/
  `sub_1400147d0`/`sub_140014560`/`sub_1400155f0`/`sub_140015610`/`sub_1400156b0`
  等控制字辅助函数清除）；notepad 39/9、Go 5920/1979、其余指标不变，golden 935/935。
  新增 MXCSR 存取与 asm effect 单测；ratchet 收紧至 **53 行 / 18 函数**。
- **CPUID/XGETBV 降为 intrinsic**（`e8ee530`）：typed L2 变量恢复前，仅对同块内
  `EAX/ECX` 输入设置可见的 `cpuid` 改写为 `__cpuidex(cpuid_regs, eax, ecx)` 并把四个
  结果赋回 GPR；对 `ECX` 可见的 `xgetbv` 改写为 `_xgetbv(ecx)` 并拆分 `EDX:EAX`。
  恢复后在声明区补入 `uint32 cpuid_regs[4];` 临时数组。输入设置不可见的站点保守保留
  `__asm`，避免把缺失的 `xor eax,eax` 误当成陈旧变量。实测 crackme raw-register
  advisory **53/18→36/18**（`__isa_available_init` 16→4、`sub_140015470` 9→4），
  notepad **39/9→37/9**（`sub_140002418` 10→8），Go 5920/1979→5916/1977；
  结构化/覆盖率与八套 golden 935 份不变。新增 CPUID/XGETBV 降级、裸输入保护与临时
  声明单测；ratchet 收紧至 **36 行 / 18 函数**。
- **64 位除法降为 `_udiv128`/`_div128`**（`70364f0`）：typed L2 恢复变量前，在
  `RDX/EDX` 与 `RAX/EAX` 初始化均可见时，将 64 位寄存器或 `qword ptr` 纯 GPR/绝对
  地址的 `div`/`idiv` 改写为 `_udiv128/_div128(rdx, rax, divisor, &rem)` 并把余数写回
  RDX；恢复后按需补入 `udiv128_rem`/`idiv128_rem` 声明。缺失初始化、复杂寻址和其它
  宽度继续保留 `__asm`。实测 crackme raw-register advisory **36/18→30/15**、
  notepad **37/9→35/7**（`sub_140004f4c`/`sub_14000717c` 清零）、Go
  **5916/1977→5899/1975**；结构化/覆盖率与 935 份 golden 不变。新增 qword 寄存器/
  内存除法、保守保护与余数声明单测；ratchet 收紧至 **30 行 / 15 函数**。
- **条件移动输出捕获为单一局部**（`15df1d6`）：typed L2 在 `cmovcc` asm 后，仅当后续
  首个 C 出现确实读取目标时才追加宽寄存器自赋值，让恢复器生成一个局部表示条件移动
  后的混合值；后续内存写与增量共用该局部，asm 边界和 warning 只保留一次。目标先被
  完整覆盖或不再使用时跳过，避免无收益 warning。实测 crackme raw-register advisory
  **30/15→26/15**（`sub_140006830` 5→1），Go 5899/1975→5893/1975；notepad 35/7、
  结构化/覆盖率与 935 份 golden 不变。新增读取/覆盖/未用门控单测；ratchet 收紧至
  **26 行 / 15 函数**。
- **基本 CPUID 叶缺 ECX 时显式传零子叶**（`ebc7809`）：若 `cpuid` 前可见 `EAX` 为字面
  常量 0 或 1，而 `ECX` 输入被发射器折叠掉，按基本叶 0/1 忽略 `ECX` 输入项的语义生成
  `__cpuidex(cpuid_regs, eax, 0)`；其它叶值（如 7）仍需显式可见的 `ECX`。实测 crackme
  raw-register advisory **26/15→23/15**（`sub_140015470` 余下 4 条清零），Go
  5893/1975→5891/1974；notepad 35/7、结构化/覆盖率与 935 份 golden 不变。新增基本叶
  降级和索引叶保守保护单测；ratchet 收紧至 **23 行 / 15 函数**。

### 6.4 当前门槛与诚实边界

| 样本 | 函数数 | 结构化 | 语义覆盖率 | L2 raw-register warnings |
|---|---:|---:|---:|---:|
| crackme | 518 | **488（94.2%）** | 98.6% | **23 行 / 15 函数**（起始 285 / 46） |
| notepad | 518 | 510（98.5%） | 99.7% | 35 行 / 7 函数 |
| corpus x64 | 31 | 31（100%） | 97.4% | 0 / 0（起始 39 / 2） |
| corpus x86 | 32 | 32（100%） | 97.6% | 0 / 0（起始 32 / 2） |

Go scratch 工程用当前二进制重建后为 2000 个函数、1807（90.3%）结构化、覆盖率 99.0%、
lint 0 findings、5891 行/1974 函数 warning；它与前一阶段记录的 3170 函数不是同一工程
状态，不直接作差值。CLI golden 八套 **935** 份通过（crackme 160、notepad 518、corpus
31、corpus86 32、go 前 60、elf 53、elf32 57、elf-cpp 24；本轮重新分析后补充 ELF
`deregister_tm_clones` 新快照，并保留 `bef7bd0` 的 3 份辅助函数快照）。`tests/golden/aarch64` 的 32 份是 cargo 测试直接比较的原始
L0 快照，不是 CLI 的规范化 L1 golden；两者不要混跑。全量验证命令见 §7。

仍未清零的边界：

- `main` 本身已无 `goto`，但 crackme 其余 30 个兜底函数仍在，主要形状是循环外跳
  （`sub_14000c6a8`/`sub_140011168` 等）、多出口共享标签与含 `break` 的循环；本阶段
  的单 flag 规则不覆盖它们。
- `strpbrk` 的 **91 个 goto**、47 路 `switch(index)` 与两处 `__asm("jmp rcx")` 未解决；
  SIMD 降级只缩短了真实表达式，没有改写其 CFG。case 30/46 标签修复后其 3 条 warning
  已清零，现在输出完整且 warning 为 0。
- crackme 剩余 23 条 warning 集中在 `__isa_available_init`（4 条缺输入导致未降级的
  `cpuid`）、`sub_140010f1c`（3 条 `sete al` 后 `return eax`）、
  `sub_14000944c`（2 条 `setne al` 返回）、`sub_14000fcf0`（2 条条件移动）、
  `memcpy`（2 条 YMM 收尾）等；
  notepad 余下 35 条集中在 `sub_140013154`（21 条）、`sub_140002418`（8 条）、
  `sub_1400081ac`（2 条缺可见 `EDX` 初始化的 `div ecx`）等；
  `memcpy` 的 2 条为上段 YMM 收尾的 `return rax` / `sfence` 边界。cpuid/xgetbv 的结果寄存器
  与 `setcc` 之后的标志值仍以 asm 边界裸名呈现，完整 intrinsic 化需要 IR 级别多返回值/
  标志模型。
- YMM/ZMM 与段寄存器/非纯 GPR 寻址的 SIMD 未降级（`sub_140013fa0` 余下的 15 处 asm 是
  未建模标志分支的比较/条件跳转）；`va_list` 仍是文本级封闭形状规范化，不覆盖
  任意变参函数或 GPU/系统调用；指针与 `size_t` 是原型呈现层类型，不改变机器宽度。

## 7. 2026-12-22 最终验证

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`（含 280+ decompiler 单测；真实 crackme L2 回归与 aarch64
  snapshot 测试通过）
- `cargo test -p recraft-ui --bin recraft -- --ignored`（11 个 UI fixture 测试）
- `cargo build -p recraft-ui -p recraft-cli`
- 5 个样本 `recraft-cli lint --level l2 --json`：全部 0 findings，warning 见上表
- 8 套 CLI `recraft-cli golden --check`：935/935，`missing: 0 / mismatched: 0`
- 5 个样本 `recraft-cli metrics --json`：crackme / notepad / corpus / corpus86 / Go 见 6.4
- 复验前均用当前二进制重新 `analyze` 临时工程，避免旧派生数据造成假差异。
