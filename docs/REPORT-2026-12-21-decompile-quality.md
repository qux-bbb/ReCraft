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
