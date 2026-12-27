# 变更日志

本项目所有值得注意的变更都会记录在此文件中。

本格式基于 [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)，
并且本项目遵循 [Semantic Versioning](https://semver.org/spec/v2.0.0.html)。

0.1.0 是首个公开技术预览。下面按使用者能感知的能力组织；从 M0 骨架到 0.1.0 的**完整**
开发记录（每条修复、每次指标变化、每个负结果）归档在
[docs/CHANGELOG-0.1.0.md](docs/CHANGELOG-0.1.0.md)。

## [Unreleased]

## [0.5.0] - 2026-12-27

这一版把 x86/x64 与 AArch64 的解码统一到纯 Rust 的 Kuna SLEIGH 运行时（移除 iced-x86 与
Capstone），AArch64 补齐中立 CFG、L1 结构化与 L2-lite；反编译器继续提升真实样本的结构恢复与
可读性。界面加入可自定义快捷键，以及反编译视图的折叠、括号高亮与按 `N` 重命名变量；MCP 默认
不限制目录、允许写工具，并完成一轮安全加固。

### 新增

- **反编译窗口支持折叠复合语句，并补齐编辑器式的行号与缩进参考线。**
  `if`/`else if`/`else`、`for`/`while`/`do`、`switch`/`case`、普通花括号块和函数体都会在
  行号左侧显示 `-` 折叠框；折叠后整条语句变成带关键字和灰色 `...` 的一行（如
  `if (v3 > 0x300) ...`），`if` 默认折叠整条 else 链，光标在 `else` 分支上时只折叠该分支。
  支持 IDA 语义的主键盘/小键盘 `-`/`+`：`-` 折叠光标所在或最内层的语句（函数体顶层仍保留
  “折叠局部变量声明”的旧快捷方式），`+` 展开光标所在的折叠行；右键菜单新增「折叠/展开语句」、
  「折叠/展开函数体」或「折叠/展开代码块」。折叠后行号保持源码行号（不再重排，跳过的行号
  直观显示折叠范围），局部声明占位行同样固定到声明区首行的行号；嵌套块按 Winc 编辑器的方式
  在各级块头所在缩进列绘制更淡的发丝参考线（函数体在 0 列、其内 for 在 4 列、if 在 8 列，
  位于块体内容左侧一档；闭合括号和同级 `} else {` 不穿过参考线），新增明暗主题各自的
  `guide` 颜色令牌；当前行行号使用强调色。右键会先把光标移到点击的行；折叠选中块会清除文本选区。
  折叠状态按函数记忆，并绑定反编译行号，改名、写回注释或切换界面语言后仍保持；新增控制流
  识别、嵌套分支/循环、行号稳定、折叠框/快捷键/右键菜单和刷新保持的回归测试。

- **反编译窗口支持对应括号高亮。** 文本光标停在 `()`、`[]`、`{}` 之一（或紧接在括号后）时，
  当前括号与同一函数内的配对括号同时叠加绿色底纹，支持跨行与嵌套，并在注释、字符串和字符字面量
  中忽略括号。底纹与语法着色、变量同名高亮和文本选区合并，优先级为选区 > 括号 > 变量；拖动选区、
  移动行光标、折叠或切换函数会按选区状态清除高亮。补充嵌套/跨行/反向匹配、错误配对、点击交互与
  样式优先级测试。

- **反编译窗口支持按 `N` 重命名变量。** 点击变量后按 `N`（或仅用方向键移到语句再按 `N`）
  打开预填当前名字的重命名卡片，支持函数参数、恢复出的局部变量（`v1`/`arg1` 等）以及栈槽；
  右键菜单也有「重命名变量…」。用户别名按函数持久化到工程（新增 `local_var` 表与
  `RenameLocalVar` 命令，schema v6），走命令总线可撤销/重做，重新分析后仍生效；清空名字
  恢复生成名。L2 在局部恢复和克隆规划之后替换整词标识符，不触碰字符串、字符字面量与
  注释；重名、保留字和生成名形态（`var_*`/`arg*`/`v1`）会被拒绝。

- **L2 恢复内置 CRT 原型、变参签名与字节数组下标。** 已由内置签名或用户命名的常见
  CRT 函数（`printf`/`wprintf`、`puts`、`fgets`、`strpbrk`、`strlen`、`memcpy`、`qsort`、
  `strcpy_s` 等）现在获得稳定的返回/参数类型与参数名；入口四条参数寄存器写入 home area
  的机器证据使签名末尾输出 `...`。printf 包装器从固定四参数变为
  `int32 printf(char* format, ...)`（完整 `va_start`/`va_list` 建模仍待后续）。局部栈槽
  被证明是字节数组后，`*(u8*)(&var_20 + i)` 渲染为 `var_20[i]`。

- **`recraft-cli lint` 显示 L2 裸寄存器警告。** L2（`--level l2` 或默认 `both`）中出现在
  C 表达式里的 x86-64 寄存器名（排除注释、字符串与 `__asm("...")`）现在按行报告为
  `raw register identifier` **advisory warnings**；不改变 `findings` 或退出码，`--json`
  增加 `warnings`、`warning_affected`、`warning_rules`、`warning_items`。crackme 当前
  285 行/46 函数，notepad 101 行/25 函数；五个样本不变量仍为 0 findings。

### 变更

- **反编译窗口的变量重命名输入改为与跳转弹窗一致的顶部浮动卡片。** `N` 与 `V` 不再使用
  会把代码行向下挤的内嵌横条，而是在窗格顶部居中显示与反汇编 `G` 跳转弹窗同宽（560 px）、
  同样式（强调色描边、圆角、标签/输入/提示三段、`▌` 光标）的浮层卡片，行位置保持不动。

- **变量重命名卡片默认全选旧名，并支持 `Ctrl+A` 全选。** 打开 `N`/`V` 重命名时旧名字带选区
  底纹显示，直接输入（含 IME 组合输入）会替换整个旧名而不是追加；`Ctrl+A` 可随时重新全选，
  选区状态下 `Backspace`/`Delete` 清空名称，`→`/`End` 收起选区回到末尾追加。

- **新增统一的「快捷键」设置窗口，全部命令快捷键集中一页并可自定义。** 入口在 `选项 → 快捷键…`
  （默认 `F1`）。页面按窗口导航、全局、导航与引用、反汇编、反编译、列表、AI 分组列出每个动作、
  当前按键和「自定义」标记；点击按键后直接录制新组合，`Esc` 取消，`Backspace`/`Delete` 清除，
  每行可恢复默认，另有「恢复全部默认」。修改立即作用于全局、反汇编、反编译、列表搜索、AI 发送
  及菜单/状态栏/命令面板提示；与同一上下文的其它动作冲突时会指出冲突动作并保持录制。
  覆盖项保存在 `gpui-state.json` 的 `shortcuts` 字段中（缺省沿用内置默认，`null` 表示禁用），
  旧状态文件可直接加载。新增模型、持久化、改键生效和设置窗口交互的无头测试。

- **gpui 版补回 IDA 同款的 `Shift+F12` 字符串窗口快捷键。** 反汇编、伪代码等任意位置按
  `Shift+F12` 都会打开/聚焦 Strings 页签（页签关掉时重新停靠并置于前台）；单独按 `F12`
  不触发任何命令。新增无头回归测试覆盖关闭后重开、前台显示、不重复建页签和裸 `F12` 不响应。

- **反编译正文不再打印内部结构横幅。** 每个函数开头的
  `// L1/L2 structure recovery (N blocks[, M goto][, frame 0x…])` 已移除，函数签名直接作为
  首行；`metrics`、`decompile --json` 与导出索引仍提供结构化/跳转统计，`// L2 params:`、
  `// prototype:` 等有用注释保留。AArch64 与 x86 两条渲染路径一致，921 份 L1 golden
  快照同步更新。

- **AArch64 解码改用纯 Rust 的 Kuna SLEIGH 运行时，移除 Capstone/C 构建依赖。**
  `recraft-decode` 的 A64 适配层从 Capstone 换成 vendored 的 `kuna-base`/`kuna-num`/
  `kuna-sleigh`（Apache-2.0，来源见 `vendor/kuna/README.md`）与 Ghidra AArch64 SLEIGH
  规格；线程本地复用 SLEIGH 引擎，`.sla` 嵌入二进制。SLEIGH 给出的结构化操作数让
  `DecodedInsn` 新增 `Shift`（`lsl #1` 等）、`Condition`（`csel`/`cset` 的 `eq`/`ne`）
  与 `Raw` 变体：A64 lifter 借此支持条件选择/条件置位和 LSL/LSR/ASR 寄存器移位，
  内存索引缩放改为正确的倍数语义（`lsl #3` 存 8）。`capstone`/`capstone-sys` 从依赖
  和 `Cargo.lock` 中消失，x86 的 iced 后端不变；`cargo test --workspace` 全绿，含
  AArch64 32 份 golden。

- **AArch64 接入中立 CFG 与 L1 结构化。** `build_cfg` 在 A64 上走
  `decoded_at` 的中立解码：按分支目标切块、连边并按入口可达性裁剪（字面量池/填充
  不再进入图）；`recraft cfg`、图视图与 L1 因此对 A64 可用。`recraft-decompile`
  新增 `lift_block_aarch64`（A64Lifter + 共享 Printer）并让 `structure_aarch64`
  复用 `Structurer` 的 if/else/while 恢复；`--structured` 与 `--l2` 的 A64 输出
  不再回退到平铺 L0。32 函数夹具
  structured 32/32、`lint --level l1` 0 findings；临时带循环/`cset`/`lsl #1` 的
  A64 样本分别输出 `while (1) { … }` 与
  `w1 = ((x0 != 0) ? 1 : 0); x0 = (x0 + (x1 << 1));`。

- **AArch64 增加 L2-lite：AAPCS64 参数名、`x0`/`w0` 返回宽度与返回值折叠。**
  A64Lifter 记录写入前读取的 `x0`–`x7`；新增 `ArgNames::from_aarch64` 与
  `recover_l2_aarch64`，`--l2` 的 A64 签名从 `void f_l1(void)` 变成例如
  `int64 fixture_00(int64 arg1)`，并把 `x0 = expr; return;` 折成 `return expr;`。
  `argN` 命名受 CFG may-analysis（含调用清寄存器）约束：被覆盖或循环回读的参数
  保持 `x0` 等寄存器名，不会把 loop-carried 值误读成入参。仍缺浮点参数、指针/
  结构体/栈槽类型推断与 CRT 原型的 A64 适配。

- **修复 AArch64 lifter 的寄存器缓存、访存宽度与写回语义。** `A64Lifter` 的 64 位
  寄存器值缓存现在会在依赖寄存器被改写时失效，且不再缓存自引用值
  （`sp = sp - 0x10`），避免旧值被重复内联；8 份 A64 L0 golden 从错误的
  `x2 = ((x1 - 2) + 1)` 修正为 `x2 = (x1 + 1)`。`ldr`/`str` 按目标/源寄存器宽度
  取 1/2/4/8 字节（此前 `w` 寄存器也当 8 字节）；pre-index `!` 进入
  `Memory.writeback`，post-index 尾随立即数写回 base，`ldp`/`stp` 同时应用内存偏移与
  写回（prologue 的 `stp` 现在真的递减 `sp`）。另支持 `subs`/`negs`
  设置下一条 `b.cond` 的条件；prologue 临时夹具的输出地址从错误的
  `((sp - 0x10) - 0x20)` 变成逐步的 `sp -= 0x10; sp -= 0x20;` + 正确的 `[sp + 0x10]`。

- **AArch64 指标统计与真实 Go/ARM64 样本适配。** `recraft metrics` 此前对 A64 一直
  报 `instructions: 0`（它仍在用 x86 的 `Lifter` 与 `insn_at`）；现在 A64 分支用
  中立解码器 + `A64Lifter` 统计，真实 Go `sieve-linux-arm64` 得到 1904 个函数、
  92254 条可达指令、**98.4% 语义覆盖率**、1052 个结构化函数（55.3%）。修复
  `neutral::operand_text` 在真实 Go 常量 `i64::MIN` 上的取负溢出；Kuna 对零移位
  打印 `LSL `（无 amount）时不再把 `x7` 索引覆盖成 `LSL`；新增 `b.cs`/`b.cc`
  条件别名、`mul`、`sbfx`/`sxtw`/`uxtw`/`sxtb`/`uxtb` 等扩展别名、`ldar`/`ldaxr`/
  `stlr`/`stlxr`/`ldxr`/`stxr`（含 b/h 变体）、`ldadd*` 原子加、`blr` 间接调用；
  调用与未建模指令会清掉寄存器值缓存。`b.cs`/`b.cc` 被真实建模后，之前被静默
  丢掉的跳转重新出现，结构化率因此略低于未建模时，但 L1/L2 的 CFG 更完整。

- **AArch64 跨基本块条件种子。** 若一个块只有唯一前驱且前驱以 `cmp`/`cmn`/`tst`
  加分支结尾，后继块开头的 `cset`/`b.cond` 现在能复原比较条件。临时夹具
  （`cmp x0,#0; b.eq; cset x1,eq; ret`）的 L1 由 `__asm("b.eq ...")`/`__asm("cset ...")`
  变为 `if (x0 != 0) { x1 = ((x0 == 0) ? 1 : 0); }`。Go 样本的 L1 inline-asm 语句
  从 1612 降到 1560，指令覆盖率保持 98.4%（剩余 `cset`/`b.ne` 的 flags 来自多前驱
  汇合或未接入的 flags 指令）。

- **AArch64 CFG 识别绝对指针跳转表并发射 `switch`。** 识别
  `adrp`/`add` 生成表基址、`ldr xN, [base, index, lsl #3]` 取 64 位绝对目标、`br xN`
  分派的模式（常量可经 `add`/`mov`/`movz` 追溯）；表项必须至少有 2 个且都落在函数
  范围内。CFG 增加 `JumpTable` 边和表目标 leader，`Structurer` 现在能把它输出为
  `/* jump table: 9 targets, selector=x3 */ switch (x3) { ... }`，并隐藏
  `x1 = ...; xN = *(u64*)(...); __asm("br xN")` 这样的 dispatch-only 语句。
  Go `sieve-linux-arm64` 上识别 2 个 switch，可达指令 92254→93265，结构化函数
  1052→1050（新目标可达后多出一些 goto；55.1%）。相对偏移表、`ldrsw`+`add` 与
  bounds check 模式尚未支持，未识别的 `br` 仍按出口处理。

- **L2 循环的多出口 trampoline 与 void 末尾 return 保持 CFG 形状。** `recraft-decompile`
  修复两处 L2 结构输出：`emit_linear` 在循环内把跳向「无语句、单后继、与已选出口具有
  相同 immediate post-dominator」的块视为另一个出口并输出 `break;`
  （`O0/findutils/find::prec_name` 之前丢掉第二个 break，生成死循环形状）；该判断只在 L2
  生效，L1 与 golden 不变。`drop_trailing_void_return` 不再删除紧跟在复合语句后的
  `return;`（`if (cond) { …; return; } return;`），只删除函数体末尾的普通 return，避免
  void 函数丢失 fallthrough 出口（`O2/gzip/gzip::flush_outbuf`）。sample-set 实测：新增
  2 个 GED perfect（`prec_name` 2 → 0、`flush_outbuf` 3 → 0），GED perfect 28 → 30
  （16.97% → 18.18%），Union 31 → 33/166（18.67% → 19.88%）；`read_shadow` 4 → 2、
  `O2/iproute2/ip::main` 127 → 125、`O0/sysvinit/init::check_init_fifo` 29 → 26。
  Type 4/159 = 2.52% 与 Compiles 82/158 = 51.90% 不变，Bytematch 平均 0.1299 → 0.1300
  （perfect 仍 2/158）。

- **L2 把 if/else 各叶子共用的 return 下沉回分支。** `recraft-decompile` 的
  `fold_shared_return_into_branches` 在函数末尾是 `return vN;`、前一条顶层语句是完整的
  `if`/`else` 链、且每条路径都以对 `vN` 的普通赋值结束时，把 `return vN;` 补到每个叶子
  赋值之后并删除共享的 return。这样生成的 C 不再多出一个合并所有出口的 CFG 块，和源码在
  各分支直接返回的形状一致。只处理 L2 的 `vN` 临时量；无 `else`、某路径不以该赋值结束或
  不是完整 if/else 链时不改动，L1 与 golden 不受影响。sample-set 本地实测：5 个 GED easy
  miss（`diffutils/diff::read_files`、`e2fsprogs/e2fsck::print_problem`、
  `iproute2/ip::print_rta_ifidx`、`libacl/libacl.so.1.1::acl_entries`、
  `x0r-usb/x0r-usb::IRC_Connect`）变为 GED=0，GED perfect 23 → 28（13.94% → 16.97%），
  Union 15.66% → 18.67%；Type 4/159 = 2.52% 与 Compiles 82/158 = 51.90% 不变，Bytematch
  平均 0.1300 → 0.1299（perfect 仍 2/158）。

- **L2 参数指针类型推断开始利用调用上下文与地址算术。** `recraft-decompile` 的
  `infer_pointer_types` 现在按镜像 ABI 取调用实参（ELF SysV 此前仍按 Win64 默认的
  `rcx`/`rdx`/`r8`/`r9` 采样，`rdi`/`rsi` 上的指针证据被跳过），并从内置/用户原型的指针
  形参（`fopen`、`strlen`、`strcmp` 等）与同镜像直接调用 `sub_xxxx` 的被调函数签名补充
  参数类型。镜像内传播只采信被调函数推断出的 `char*`，且是弱证据：不覆盖已有的内存宽度
  证据，也不覆盖只读取 32 位半寄存器的 `int` 参数。地址别名从直接寄存器复制扩展到
  `rax = rdi`、`lea rax, [rdi + 0x400]` 等常数地址算术，经派生寄存器的 load/store 仍归到
  原参数。sample-set 本地实测（166 个 x86 目标）Type perfect 3 → 4（1.89% → 2.52%），
  平均准确率 11.64% → 12.40%，非零函数 76 → 77，Union 15.06% → 15.66%；GED 13.94% 不变。
  代价是 Compiles 53.16% → 51.90%、Bytematch 平均 0.1331 → 0.1300（perfect 2/158 不变）。

- **DecBench 导出的伪 C 改用标准固定宽度类型拼写。** `recraft-cli decbench` 把 L2 输出里的
  `uint64`/`uint32`/`uint16`/`uint8`/`int64`/`int32`/`int16`/`int8`、转换用的
  `u64`/`u32`/`u16`/`u8` 以及 `f64`/`f32` 统一改写为 `uint64_t`/…/`double`/`float`；
  字符串、字符字面量与注释保持原样，不触碰其他标识符。DecBench 的 `type_match` 只归一化
  标准拼写，`uint64`/`u64` 这类宽度别名匹配不到 DWARF 真值；GUI 与 golden 的 IDA 风格伪 C
  不变。sample-set 本地实测（166 个 x86 目标）Type 平均准确率 0.98% → 11.64%，非零函数
  9 → 76，Type perfect 0 → 3（1.9%），Union 13.86% → 15.06%；GED 13.94% 不变。

- **MCP 默认不限制可操作目录，可按需启用目录白名单。** `open_program` / `save_project`
  默认可以读取或写入服务器进程有权限访问的任意路径；传入一个或多个 `--allow-dir DIR`
  （CLI）或在 MCP 面板「限制到目录…」中添加目录后启用白名单，仅允许用户项目目录、启动时
  预打开项目所在目录（仅 CLI 有）和显式配置的目录；不传参数或点击「取消目录限制」恢复不
  限制，CLI 旧配置里的 `--allow-dir` 沿用原来的白名单语义。保留 1 GiB 导入上限、
  `save_project` 不覆盖已有目标、HTTP 令牌与 Origin 校验；状态文件里没有 `allow_dirs`
  时默认为空（不限制）。

- **MCP 默认允许写工具，可切换为只读。** `serve-mcp` 不传参数时默认注册 `rename`、
  `set_comment`、`set_prototype`、`apply_type`、`define_function`、`define_struct`、
  `batch`、`undo` 等 journaled 写工具；需要只读时传 `--read-only`（CLI）或在 MCP 面板
  勾选默认关闭的「只读模式（禁用写工具）」。旧参数 `--write` 仍被接受但已无作用；MCP 面板旧状态里的
  `write` 字段被忽略（默认仍为可写），stdio 配置片段在只读时生成 `--read-only`。
  `open_program`/`save_project` 的目录限制开关与写工具开关相互独立。

### 修复

- **反编译窗口按 `X` 不再跳到反汇编页，交叉引用窗直接叠在反编译视图上。** 此前反编译视图
  自己不能画交叉引用窗，workspace 只能把「反汇编」页签抬起来显示叠在列表上的窗口，用户按
  `X` 就看到窗口和页签一起被切走。现在反编译视图拥有同样的 IDA 式浮窗（四列方向/类型/地址/
  文本、当前行、底部提示）：窗口打开期间方向键/Home/End 只移动窗口光标，`Ctrl+C` 复制选中行，
  Enter/双击跟随，Esc 或 × 关闭，下面伪代码的行光标与选区不被打扰；跟随代码引用仍留在反编译
  页（跨函数切换并覆盖语句，局部变量按行身份定位），只有数据目标退回反汇编。来源为反汇编的
  `X` / `Ctrl+J` 仍把浮窗放在反汇编页，并关闭另一边可能遗留的浮窗；窗口镜像的「交叉」页签
  照旧同步。

- **反编译窗口的 `X` 快捷键按光标下的符号查交叉引用，行为回到与 IDA 对齐。** GPUI 重写后
  只剩「行内字面量 / 行地址」两种目标，丢失了 egui 已有的按名字解析。现在与 IDA 一样认光标
  下的名字：局部变量（签名参数、声明块变量、改过名的栈变量）列出本函数里用到它的行，类型
  字母为定义 `define` / 写入 `write` / 读取 `read` / 取地址 `offset`；函数名、全局量、导入名、
  `sub_…`/`qword_…` 自动名与 `0x…` 地址按地址列出 `xrefs to`；字符串字面量按其数据地址列
  引用。光标落在空白、标点、关键字、类型或寄存器上时仍按该行地址查；未知标识符（结构体字段
  等）在状态栏提示「没有交叉引用」，不再弹空窗口。反编译视图发出的引用跟随（Enter/双击）后
  回到反编译视图：同函数只移动光标，跨函数切到该函数并停在覆盖该地址的语句（折叠块自动展开），
  局部变量的使用行按行身份定位（声明行常与签名共用函数起始地址），只有数据目标退回反汇编。
  纯键盘的行游标没有文本光标时，按行内首个字面量 / 局部变量 / 自动名 / 地址解析，保持原有
  行游标操作习惯；回归测试覆盖真实点击 `v1` 后按 `X`、局部变量使用行分类、跨函数跟随、数据
  回退与未知符号提示。

- **反编译窗口的变量重命名现在支持中文等 Unicode 名称。** 变量名校验改为允许 Unicode
  字母/数字与下划线（仍拒绝空白、标点、C 保留字、`var_*`/`arg*`/`v1` 生成名形态和重名，
  按字符数限制 64），变量重命名不再走只允许 ASCII 的符号名校验；伪代码窗口的声明识别也
  与 `identifier_ranges` 统一为 Unicode 规则，中文局部变量可以正常参与声明折叠、同名高亮、
  再次重命名与撤销；栈槽同样支持中文别名。补充核心、反编译 L2 渲染、窗口解析/交互与
  workspace 端到端回归测试。

- **反编译窗口恢复文本选择与复制。** 支持鼠标拖选（含跨行和反向拖选）、`Shift+`单击
  扩展选区、`Ctrl+A` 全选与 `Ctrl+C` 复制；选区按实际字形命中并排除行号栏，没有选区时
  复制当前行。右键菜单新增「复制」，折叠声明、切换函数和键盘导航会清除选区。

- **打开已有工程时恢复上次查看的函数。** 每个工程最近所在的函数起始地址写入
  `gpui-state.json` 的 `last_functions`（按工程路径分别记忆）；再次打开时，函数窗口选中并
  滚到该函数，反汇编与反编译同步回到同一函数。旧状态文件没有该字段时维持原落点；记录的函数
  已失效时回退原落点。浏览数据（例如跟随字符串）不会覆盖这个工程的上次函数。

- **L2 反编译：跨层退出、`va_list`、stdio 类型与 SSE intrinsics 可读性提升。**
  `main` 内层失败早退不再跨作用域 `goto`，改为独立 flag + `break` 并用 flag 保护成功
  尾（crackme 结构化 485→486/518、fallback 33→32）。printf 包装器（仅封闭的 MSVC
  x64 home-area 形状）呈现 `va_list ap; va_start(ap, format);`；原型解析新增
  `char*`/`void*` 等指针返回、`FILE*` 与 `size_t`，扩充 stdio 签名。变量恢复精确建模
  向量/`rep` 字符串/`mov`/`cmov`/`setcc`/`xchg` 等 asm 写集，SSE 纯寄存器指令降为
  `_mm_cmpeq_epi8`/`_mm_movemask_epi8`/`_mm_or_ps` 等 intrinsic 赋值；纯 GPR 寻址内存源
  （`base+index*scale+disp` 与绝对地址）也安全降级，并扩展到 XMM 搬移/load/store、
  `vmovq` 抽取、VEX 移位、`cvtdq2pd`、标量 `sd/ss` 算术与 FMA；未降级 asm 的 XMM 输出
  带污染保护以免跨越未知写。已识别的变参包装器内还会传播只读一次的纯局部拷贝、删除
  无读取的纯常量/标识符赋值并清理无引用声明（printf 不再保留多余的 v4/v6/栈槽局部）。
  crackme
  raw-register advisory 从 285 行/46 函数降至 **143 行/40 函数**（后续不可达尾部清理再降至
  **81 行/32 函数**），corpus/corpus86
  清零；return 尾复制保留 switch `case N:` 前缀并包裹块体，修复 SIMD 跳表臂漏标签。
  新增/更新单测与真实 L2 回归 ratchet，补齐 ELF golden 3 份恢复函数快照并刷新 strpbrk。
  详见 [docs/REPORT-2026-12-21-decompile-quality.md](docs/REPORT-2026-12-21-decompile-quality.md) §6–7。

- **基本 CPUID 叶缺 ECX 时显式传零子叶。** typed L2 对可见 `EAX` 为 0/1 且未显式
  设置 `ECX` 的 `cpuid` 生成 `__cpuidex(cpuid_regs, eax, 0)`；索引叶仍要求子叶可见。
  crackme raw-register advisory **26/15→23/15**，Go **5893/1975→5891/1974**；
  notepad 35/7、结构化/覆盖率与 golden 不变。

- **条件移动输出捕获为单一局部。** typed L2 在 `cmovcc` asm 后仅当后续首个 C 读取
  目标时补宽寄存器自赋值；完整覆盖或未再使用则跳过。crackme raw-register advisory
  **30/15→26/15**（`sub_140006830` 5→1），Go 5899/1975→5893/1975；notepad 35/7、
  结构化/覆盖率与 golden 不变。

- **64 位除法降为 `_udiv128`/`_div128`。** typed L2 对同块可见 RDX/RAX 初始化的
  `div`/`idiv` 寄存器或 `qword ptr` 内存形式生成除法 intrinsic，并将余数写回 RDX；
  缺失初始化或复杂形式保守保留 asm。crackme raw-register advisory **36/18→30/15**，
  notepad **37/9→35/7**，Go **5916/1977→5899/1975**；结构化/覆盖率与 golden 不变。

- **CPUID/XGETBV 降为 intrinsic。** typed L2 对同块可见 `EAX/ECX` 初始化的 `cpuid`
  生成 `__cpuidex(cpuid_regs, …)` 与四个结果赋值；可见 `ECX` 的 `xgetbv` 生成
  `_xgetbv(ecx)` 并拆分 `EDX:EAX`；缺输入的站点保守保留 asm。crackme
  raw-register advisory **53/18→36/18**，notepad **39/9→37/9**，Go
  **5920/1979→5916/1977**；结构化/覆盖率与 golden 935 份不变。

- **MXCSR 存取降为 SSE 控制 intrinsic。** typed L2 将 `stmxcsr`/`ldmxcsr` 的栈槽形式
  映射为 `_mm_getcsr()`/`_mm_setcsr(var)`；加载在变量恢复后改名，避免破坏返回值链。
  `asm_effects` 明确这两条指令不写 GPR。crackme raw-register advisory
  **62/24→53/18**（notepad 39/9、Go 5920/1979 不变），结构与 golden 935 份不变。

- **简单内存原子操作降为 interlocked intrinsic。** 32/64 位纯寄存器源、纯 GPR 或
  绝对地址的 `lock cmpxchg`/`xchg` 分别降为 `_InterlockedCompareExchange[64]` /
  `_InterlockedExchange[64]`；8 位、复杂地址、纯寄存器形式和 `cmpxchg8b/16b` 保守
  保留。`asm_effects` 补全 `cmpxchg`/`cpuid`/`xgetbv` 的隐式输入读。
  crackme raw-register advisory **66/28→62/24**，notepad **60/18→39/9**，
  Go **5975/1999→5920/1979**；结构化/覆盖率与 golden 935 份不变。

- **寄存器宽乘除降为显式半结果。** typed L2 将单操作数 `mul`/`imul` 的 32/64 位寄存器
  形式拆成高/低半赋值（64 位高位用 `__umulh`/`__mulh`）；32 位 `div`/`idiv` 仅在
  可见 `EDX/RDX` 初始化时拆成被除数、余数与商，否则保守保留 `__asm`。同时补记宽乘除的
  隐式寄存器读。crackme raw-register advisory **81/32→66/28**，notepad **68/23→60/18**，
  Go **6049/2014→5975/1999**；结构化、覆盖率和 L1 golden 不变，新增宽乘除/保守保护/
  隐式读单测。

- **结构选定后删除顶层 `return` 后的不可达尾部。** 仅移除顶层无条件 `return` 之后
  无 live `goto` 指向、且不拆开仍被跳入循环的括号平衡区域；保护被保留代码引用的标签，
  并刷新 L2 header 的 `goto` 计数。crackme 结构化 **488/518（94.2%）**、fallback 30，
  raw-register advisory **81 行/32 函数**；notepad warning **68/23**（`sub_140012f3c`
  13→0、`sub_140011af8` 7→0、`sub_140013154` 42→29）；Go 结构化 **1807/2000（90.3%）**。
  新增 4 个安全单测，刷新 5 份 L1 golden，并补入重新分析发现的一份 ELF
  `deregister_tm_clones` 快照（总计 **935** 份）。

- **后向直接调用目标不再丢失，填充幽灵函数不再进入函数表。** 函数扫描的 `target <= start`
  过滤此后只作用于非直接调用边；位于调用者之前的 `call` 目标（如静态 CRT 的 printf
  包装器调用的 8 字节 `sub_140001000`）会进入函数表；非调用边落到 `int3`/`nop` 对齐
  填充时不制造函数。crackme 495→**518** 个函数，与 IDA 的共同起点 489→**516**/530；
  notepad 506→**518**。golden 同步刷新：crackme 新增 9 个真实函数并补全 3 个调用的实参，
  notepad 新增 13 个函数、补全 8 个调用实参并删掉 1 个 `int3` 幽灵快照；Go 前 60 个快照
  替换 4 个旧函数，corpus / corpus86 不变。详见
  [docs/REPORT-2026-12-21-decompile-quality.md](docs/REPORT-2026-12-21-decompile-quality.md)。

- **安全加固：解析器、MCP、AI 传输与 CI。** DWARF v5 行表条目按固定上限、剩余字节与
  路径总字节预算解析，不再按文件内 `count` 直接分配；MCP 实例工具限制在允许目录内
  （默认用户项目目录 + 预打开项目目录，`--allow-dir`/面板可追加），导入上限 1 GiB；
  MCP bearer token 与 HTTP 会话 id 改用操作系统 CSPRNG，HTTP 头部/行读取和连接线程有
  硬上限，会话 id 校验格式且 `initialize` 不再覆盖已有会话；AI provider 身份按精确 HTTPS
  host 识别，明文 HTTP 携带密钥仅允许 loopback，chunk 响应边界与响应体大小安全；
  Unix 状态/设置文件收紧为 0600 且不再回退当前目录；CI Actions 固定 commit SHA、
  最小化权限、校验 Inno Setup SHA-256 并把 advisories 纳入 cargo-deny（同时升级
  `serde_json`、`url`、`rusqlite`/`libsqlite3-sys` 修复已披露漏洞，`deny.toml` 仅记录
  gpui 传递依赖中无可用升级的 unmaintained 公告）。同步更新
  `SECURITY.md`、`docs/MCP.md`、`docs/AI.md` 与提示词中的工具输出不可信提示。

- **AI 侧栏聊天输入框只在聚焦时显示闪烁光标，AI 设置窗口支持 Tab / Shift+Tab 切换输入框。**
  侧栏提示词编辑器原先未聚焦也画固定竖线；现在与设置窗口共用 `CaretBlink` 计时，只在提示词获得
  键盘焦点、窗口激活且助手空闲时绘制，每 500 ms 闪烁，点击 / 按键 / 输入法编辑立即恢复并重置，
  失焦隐藏，窗口重新激活后继续闪烁。设置窗口的字段与系统提示词编辑器登记为 GPUI tab stop，
  `Tab` / `Shift+Tab` 按视觉顺序循环，仅遍历当前渲染的可编辑字段（预设模式跳过端点、模型与
  密钥变量，折叠后跳过提示词编辑器）；折叠编辑器或切换模式隐藏当前焦点字段时清除焦点，下一次
  `Tab` 从首个可见字段开始。新增 UI 回归测试
  `ai_prompt_caret_shows_only_while_focused_and_blinks` 与
  `tab_moves_focus_through_the_visible_editable_fields`；`docs/AI.md` 同步。

- **AI 设置窗口只在输入框获得焦点时显示光标，并让光标闪烁。** 原先每个单行输入框和系统提示词编辑器
  都会同时画一条固定竖线；现在只有被点击获得键盘焦点的可编辑输入框才画光标，光标每 500 ms 在显示 /
  隐藏间切换。点击输入框、按键或输入法编辑都会先重新显示光标；切换输入框、收起系统提示词编辑器或
  窗口失去激活时不再画旧光标，窗口重新激活后继续闪烁。新增 UI 回归测试
  `only_the_focused_field_shows_a_blinking_caret`。

- **AI 助手在未配置模型时不再发送提问、不再误报 "does not support tool calls"，也不再把状态显示成「就绪」。**
  面板按 `ai-settings.json` 的真实 `enabled` 初始化状态行（已配置显示「就绪」，未配置显示
  「AI：点击此处打开设置，配置模型与密钥」）；有工程但未配置时，工具栏下方显示「尚未配置
  AI 助手」提示与「打开 AI 设置…」按钮。此时按 Enter / Ctrl+Enter 或点「分析」会保留输入框
  草稿，不追加用户消息、不启动 worker、不写红色错误消息；「分析」被拒绝时也不会用内置分析
  问题覆盖用户已输入的草稿。「新对话」以及回答/报错结束后的状态都按当前配置重算，未配置时
  保持配置提示，不再谎报「就绪」；收到错误事件时会重新读取设置，避免配置被移除后界面状态
  过期。`UnavailableProvider` 覆盖了工具调用入口，普通完成与 `complete_chat*` 都返回
  `no LLM provider configured; open AI settings and set an endpoint, model and API key`，
  而不是基类默认的 "this provider does not support tool calls; configure an OpenAI-compatible
  endpoint"。新增 UI 测试 `ai_pane_without_provider_prompts_for_setup_and_keeps_the_draft`、
  `ai_new_chat_status_follows_the_provider_state`、`ai_poll_finish_does_not_claim_ready_without_a_provider`
  与 `recraft-ai` 单测断言；`docs/AI.md` 同步。

## [0.4.0] - 2026-12-20

这一版把 gpui 版扶正为 ReCraft 的唯一界面，并按 IDA 的交互补齐反汇编、反编译与 AI 助手；
Windows 安装包从 WiX MSI 换成同时带中英文向导的 Inno Setup。反编译器加入有界无环局部节点复制
并修复循环出口尾复制，notepad 结构化率达到 98.4%；AI 助手支持流式多轮对话、思考内容与独立
设置窗口，MCP 服务器可直接在 GUI 内启停。

### 新增

- **「窗口」菜单恢复 IDA 的语义：动态列出当前真实打开的 dock 标签。** 列表取自 dock 的实时布局树
  而不是 Pane 种类表：关闭的面板立刻消失，重新聚焦/添回后再次出现；当前窗口前带 ✓ 并标记为
  选中，点击任一条即切到对应面板并交出焦点。列表后以分隔线接「重置布局」与「关闭当前面板」，
  其中关闭的是菜单里打勾的那个窗口。视图菜单仍只是“可打开的种类”目录。新增
  `window_menu_lists_only_the_open_dock_tabs`、
  `window_menu_checks_the_current_window_and_click_switches`、
  `window_menu_marks_a_mouse_picked_tab`、
  `window_menu_closes_the_current_window_and_keeps_reset` 四项 UI 测试；`docs/DEMO.md` 同步；
  `docs/UI.md` 新增「视图与窗口」一节作为术语定义（README 索引、FAQ 与 `Pane` 的代码注释同步）。

- **AI 助手恢复可点击的设置入口与完整的独立设置窗口。** AI 面板工具栏新增「设置」，状态行
  可点击，「选项」菜单新增「AI 设置…」；三处都打开独立的「AI 设置」窗口（已打开时提升原窗口，
  关闭丢弃未保存的草稿），不再像之前那样把聊天面板整块换成没有入口的四字段表单。窗口内可选
  DeepSeek / OpenCode Go / 自定义 OpenAI 兼容模式：预设端点只读、模型用下拉；自定义可编辑
  端点、模型与密钥变量名。API 密钥默认掩码，可显示/隐藏、复制或「清除密钥」；切换模式或改
  自定义端点时旧密钥留在旧端点，新端点只恢复自己记住的 key，不会把旧 key 发到新地址。最大
  token 可改（1024–65536）。「系统提示词」区默认折叠，支持中/英提示词切换、按窗口宽度软换行
  的多行编辑、保存与恢复内置；提示词改动在新对话中生效。所有设置文本框都有光标、选区、剪贴板、
  撤销和中文输入法候选窗；保存后下一次提问即读取新设置。切换与密钥记忆逻辑下沉到 `recraft-ai`
  （`ProviderMode::from_settings`、`ProviderSettings::switch_mode` / `set_endpoint` /
  `clear_api_key`），并补了切换不串 key、清除只影响当前 provider 的单测；`recraft ai ask` /
  `ai provider` 改为读取 `ai-settings.json`（文件优先，无文件时回退环境变量）。新增 UI 测试
  `ai_settings::tests::*`、`text_input::tests::*`、`options_menu_offers_ai_settings_and_the_window_opens_once`、
  `the_ai_pane_gear_and_status_line_ask_for_the_settings_window`；README、README.en、
  `docs/AI.md`、`docs/DEMO.md` 与 ADR-017/018 已同步。

- **AI 助手补齐流式多轮对话的交互。** 回答随流式输出实时刷新，思考内容在可折叠块中展示，
  正文可拖选并用 Ctrl+C 复制；工具调用前的旁白会撤回，最终回答只保留一个气泡，结束后仍可继续
  追问。聊天记录全部进入带滚动条的滚动区，位于底部时自动跟随，上翻后不打断阅读。输入框支持
  按栏宽软换行的多行编辑并随内容长高：Enter 发送、Shift+Enter 换行、Ctrl+Enter 也发送、Esc
  清空，粘贴、选区、撤销与中文输入法均可用；未打开工程时提示先打开文件或项目并保留草稿。
  回答、工具与错误文字会跟随当前主题配色，面板标题栏不再出现与关闭按钮重复的省略号菜单。
  新增对应 UI 回归测试。

- **反汇编窗口的行尾注释现在与指令同行显示，续行仍接着排在下面。** 对照 IDA 的列表：普通
  `; 注释` 的首行跟在指令的代码（含字面量）之后，落在固定注释列；代码过长越过该列时注释整体右移
  并留出间隔，不再单独占下一行。多行注释与 96 字折行产生的续行从下一行开始，并与首行的 `;` 对齐。
  `;` 重编辑仍预填原始多行文本，`Ctrl+C` 复制的首行注释也跟在指令同一行；`CODE XREF` / `DATA XREF`
  交叉引用仍在自己的行上按固定注释列排列，反编译窗口的 `//` 显示不变。新增同行、续行对齐、代码越过
  注释列时右移与复制文本的回归测试。

- **反汇编与反编译的注释输入现在支持多行，和 IDA 的 `Please enter text` 编辑器一样。** 实测 IDA：
  `;` / `/` 打开的注释窗是同一只多行编辑框，Enter 在框内换行，Ctrl+Enter 才确认，重开带原注释。
  现在两处的注释输入窗：Enter 插入换行、Ctrl+Enter 提交、Esc 取消；退格会跨行删，中文输入法的组合
  预览仍跟着最后一行，文本增多时窗口围绕视图中心向上下长高。反汇编窗口重按 `;` 会预填已有注释；
  提交后反汇编注释首行贴在指令同一行右侧（按 96 字折行仍生效），续行对齐在首行 `;` 下方，反编译
  续行继续对齐在 `//` 下方；清空后仍是删除注释。`G`/`N`/函数原型与 `V` 改名仍是 Enter 提交的单行
  输入。新增分行/折行、预填、Enter 换行与 Ctrl+Enter 提交、窗高随内容增长的回归测试。

- **反编译窗口可点选变量并高亮同名项。** 单击伪代码里的变量名（函数参数、声明块中的局部变量，
  以及经 `V` 改名后的名字）后，当前函数内每一处整体同名的出现都会铺上主题强调色底纹；
  `v22` 这类更长标识符的子串、字符串与注释里出现的同名文字、`arg->field_8` 这样的成员访问都不
  参与高亮。再点另一个变量会切换；点击关键字、空白/行号栏或按 Esc、方向键/翻页/Home/End 会清除；
  折叠局部声明时仍保留选中，刷新/跳转到新函数时清除。语法着色与高亮底纹按字节区间合并，互不覆盖；
  新增 locals 解析、区间高亮与模拟点击的回归测试。

- **关于页面增加项目 GitHub 地址。** 帮助 → 关于 的卡片现在显示
  `https://github.com/qux-bbb/ReCraft`，点击通过系统默认浏览器打开；地址取自包元数据
  `CARGO_PKG_REPOSITORY`，测试覆盖显示与打开链接。

- **反编译窗口的局部变量声明可以折叠。** 函数签名下那一长串 `uint32 v1; // rax` /
  `uint8 var_30[0x28]; // [rsp+30h]` 声明区现在可以收起：声明区首行的行号左侧有 `-` 折叠框（收起后变成 `+`），
  点击即可在完整声明与单行 `// [局部变量声明已折叠，按 + 展开]` 之间切换；与 IDA 一样支持小键盘 `-`/`+`
  （主键盘的这两个键同样可用）和右键菜单「折叠/展开局部变量声明」。折叠状态按函数分别记忆——切到别的函数再回来、
  改名或切换界面语言导致重新渲染后仍保持；光标会留在原来阅读的语句上（在声明区里时落到折叠行），行号随当前显示行
  重排，声明区没有内容时既不显示折叠框也不显示该菜单项。

- **反编译视图的交叉引用（`X`）：函数名、全局量、字符串字面量与局部变量都能查引用，跟随之后仍停在
  反编译视图。** 在反编译视图里把光标放到一个名字上按 `X`（或右键该行选「交叉引用」），打开 IDA 的
  `xrefs to …` 窗口，按名字的种类决定列什么：函数名（含改名后的名字）、`sub_`/`loc_`/`locret_`/`unk_`
  这类自动名与 `qword_`/`dword_`/`word_`/`byte_`/`xmmword_`/`off_`/`stru_`/`asc_` 这类数据自动名、以及
  导入与改名后的全局量，都解析成它拼出的地址，列出 `xref` 表里的调用 / 跳转 / 数据引用；双击字符串
  那一套也接了进来——光标在字面量里就列出对该字符串数据的引用；局部变量（签名参数、声明块里的
  `v1`/`var_XX`、用户改过名的栈变量）没有地址，于是列出**本函数里用到它的每一行**，类型字母 `w`
  定义/写入、`r` 读、`o` 取地址，地址列写 `sub_xxx:loc_xxx`。跟随规则按「问题在哪个视图里问的」走：
  反编译视图发出的交叉引用，回车/双击后**回到反编译视图**——目标在别的函数就把视图切到那个函数
  （带历史，Esc 可回），落在覆盖该地址的那条语句上并加高亮（调用点常常不是语句的第一条指令，所以
  按「覆盖」而不是「等于」找行），同函数内则只移动光标；只有目标本身是数据（伪代码里没有对应行）时
  才退回反汇编。从反汇编 `X`（或列表行菜单）打开的对话框仍跳反汇编，行为不变。名字解析不了（结构体
  字段、无意义的标识符）时状态栏直接说明，不打开空窗口。为此 `recraft_decompile` 新增
  `declared_locals`/`declares_local`（从渲染出的签名与声明块取本函数的局部名，用户改名另由会话补上），
  UI 新增 `labelled_address`（把 IDA 风格的自动名解析回地址）；注释与字符串里的同名文字不算引用，
  所以 `"v1 = %d"` 不会出现在 `v1` 的引用列表里。窗口还会**标出「当前引用」**：打开时行首的箭头指向
  光标所在那一条引用（反汇编里是光标那条指令自己发出的引用），行光标也落在这行；方向键上下移动时
  箭头留在原处，一眼就能看出列表里哪一行是刚才读的那处代码。光标放在**写成 `0x…` 的地址**上也能查
  （含 `__asm("… [0x…] …")` 字面量里的地址）：`0x…` 落在映射区内就按该地址列出引用，偏移量
  （`+ 0x30`）这类常量不算地址，仍按「没有引用」处理。

- **GUI 里直接开 MCP 服务器（菜单 `MCP → MCP 服务器…`）。** 面板在 GUI 进程内监听
  `127.0.0.1:8765/mcp`：`启动服务器` / `停止服务器` 即时生效，端口默认固定为标准端口
  （取消勾选可自行输入，0 等同空着不填），`随 ReCraft 启动` 让窗口一打开就监听，端口被占用
  时错误直接进状态栏。HTTP 传输沿用 CLI 的 Bearer 令牌、状态化会话与 Origin 校验，令牌可
  复制/重新生成；默认只读，勾选 `允许写工具` 后额外注册 `rename`/`set_comment`/… 等可撤销的
  写工具（下次启动生效）。面板按 `本地 HTTP` / `标准输入/输出` 给出对应的 `opencode.json`
  条目（`mcp.servers.recraft`，HTTP 带 `oauth: false` 与 Authorization 头）和一行
  `opencode mcp add …` 命令，可复制或另存；下方列出当前会注册的全部工具，与 `tools/list`
  同源。设置随窗口状态保存在 `%LOCALAPPDATA%\ReCraft\gpui-state.json` 的 `mcp` 键。为此
  `recraft-mcp` 新增可停止的 `serve_http_listener_until`，面板托管的服务器与 `serve-mcp --http`
  共用同一套会话、令牌与协议校验（空注册表启动，客户端用 `open_program` 打开任意程序）。

- **反编译器加入有界无环局部节点复制（Phase 1）。** 在常规结构化之后，对最终清单里仍残留的
  `goto loc_…` 规划无环的局部克隆区域，并重定向另一条臂汇入汇合点的边，从而把共享尾声、错误
  出口就地展开（notepad 的 `sub_140004f4c`、`sub_14000e950`、`sub_1400206b4` 由此完全
  结构化）。单区域预算为 5 块 / 64 指令，函数总克隆块不超过原块数 50%，超过 512 块的巨型
  函数不参与；只接受无重复标签、无 `goto loc_…`、行数不超过基线 `2×+16` 的渲染，否则保持
  原输出。notepad 结构化率 97.8%→98.4%（495→498/506，回退 11→8），Go 2994→2998/3261；
  L1+L2 lint 六套 0 findings，919 份 golden 全部通过。详见
  [docs/REPORT-2026-12-19-local-clone.md](docs/REPORT-2026-12-19-local-clone.md)。

### 变更

- **巨型函数的 L2 变量恢复提速约 24 倍。** notepad 的 45 KB 状态机函数（`sub_140013150`，
  1620 块、13,075 行 L2、3445 个局部声明）`--l2` 反编译在 debug 构建下从约 **20.3 s** 降到
  约 **0.8 s**。耗时来自三个后处理 pass 对每个局部声明重复全表扫描并逐字符切词；现在
  `inline_single_use_parameter_copies`、`drop_write_only_locals`、`inline_literal_locals`
  都改为单趟按行索引，并保留既有选择顺序与提前退出边界，因此 L2 文本与旧实现逐字节一致
  （对比 7 个工程共 1046 个函数无差异）。详见 [docs/PERF.md](docs/PERF.md)。

- **列表搜索改为 IDA 式按需激活。** Functions / Strings / Names / Imports / Exports / Segments / Xrefs
  顶部现在是未激活的轻量搜索框（提示「点击或按 Ctrl+F 激活搜索」），选中窗格、按窗格快捷键或直接在列表里
  打字都不会再自动进入实时过滤。只有 **Ctrl+F** 或**鼠标点击搜索框**才把键盘交给搜索字段并显示计数与
  `Esc 清空并收起` 提示；此时输入才按子串实时过滤，`Esc` 清空过滤并退回列表，点击列表行也会退出搜索
  （保留已有过滤，之后在列表里打字不会改搜索词，再按 `Esc` 可清掉它）。`搜索 → 搜索函数/字符串/名称`
  仍会显式激活对应列表的搜索框。测试 `list_search_waits_for_ctrl_f_or_click_and_esc_closes`、
  `strings_search_uses_the_same_explicit_activation`、`search_menu_explicitly_activates_the_lists_search_box`。

- **界面只剩 gpui-kit 一条线，egui 版退役（ADR-019）。** `crates/recraft-ui` 现在是 gpui 应用
  （原 `crates/recraft-ui-gpui`），产物从
  `crates\recraft-ui-gpui\target\debug\recraft-gpui.exe` 换成 `target\debug\recraft.exe`；
  crate 进入产品 workspace，`cargo build/test/clippy --workspace` 从此覆盖 GUI，最低 Rust 版本
  提到 1.90，`gpui-kit` 钉在 `=0.11.0`。egui/eframe/egui_dock/fluent 依赖与 21k 行 `app.rs`
  一并删除，CLI、MCP、分析核心与反编译输出一字未改。窗口尺寸/布局/主题/缩放/语言仍存
  `%LOCALAPPDATA%\ReCraft\gpui-state.json`（egui 的 `layout.json` 不再读取）。打包只剩一个
  `recraft.exe` 载荷：`scripts/package-gpui.ps1`、`scripts/verify-gpui-setup.ps1`、
  `packaging/inno/recraft-gpui.iss` 与 `gpui-preview` workflow 删除，冒烟脚本改为
  `scripts/smoke-ui.ps1`（启动 release 二进制、渲染一帧）。装过 `ReCraft GPUI` 预览版的机器
  先在“已安装的应用”里卸载它，再装新的 ReCraft。egui 还能补的体验项（伪代码横向滚动、可
  选格子的十六进制、跨面板 CopyFocus、AI 分组标题等）不随本次移植，后续直接按 IDA 行为重做。

- **gpui 产品版补齐常用逆向工作流。** 支持打开文件（PE/ELF 自动导入）与拖放打开工程或二进制、
  最近工程子菜单、浅色/深色主题、整窗 UI 缩放（Ctrl+= / Ctrl+- / Ctrl+0）以及反汇编与反编译
  间的 Tab 切换；字符串列表可编辑、隐藏并切换隐藏表头；反汇编裸 `U` 取消定义、`A` 标为
  字符串，选项菜单可重新分析并取消。

- **交叉引用窗口（`X` / `Ctrl+J`）按 IDA 重做。** `X` 现在对**光标下的项**发问——
  指令直接寻址的字符串/全局量，或 `call`/`jmp` 的目标（IDA 的 *Jump to xref to operand*），
  没有可解析项才退回行地址；窗口标题改用符号名（`交叉引用 main`），列改成 IDA 的四列
  **方向 / 类型 / 地址 / 文本**：方向以发问处为基准写 `向上/向下`，类型字母 `p/j/o/r/w`
  （与反汇编行尾的 `; DATA XREF: …o` 共用 core 的 `xref_letter`；`.pdata`/`lea` 记 `o`，
  写内存记 `w`，其余数据引用记 `r`），地址用 `main+107` / `.pdata:0000000140002500` 拼写，
  文本是另一端那条指令，`.pdata` 行显示 `RUNTIME_FUNCTION <rva …>`，字符串目标在行尾附
  `; '…'`。打开时行光标落在光标处那条引用上并标 `▶`，`Ctrl+C` 按列复制选中行；`1/2/3`
  类型过滤是自造交互，删掉。反编译视图的 `X` 仍先解析字符串字面量，其次按行内名字
  （函数/全局/导入/`sub_…` 自动名/`0x…` 地址）解析，方向以语句地址范围为基准。
  测试：`xref_window_draws_four_columns`、`ctrl_c_in_the_xref_window_copies_the_selected_row`、
  `listing_x_resolves_a_string_operand`、`xref_rows_carry_a_label_text_and_type_letter`、
  `pseudo_identifiers_keep_names_and_printed_addresses`。仍未移植：停靠/多开窗口、Search 框、
  反编译视图里跟随后留在反编译。

- **Windows 安装包从 WiX MSI 换成 Inno Setup。** 一个 `setup.exe` 同时带简体中文与英文向导
  （启动时选择语言，默认跟随系统 UI 语言），安装时可改安装目录，并在“附加任务”页选择是否把
  `recraft-cli` 加入系统 PATH、是否创建桌面快捷方式、是否添加“用 ReCraft 打开”右键菜单
  （三项默认勾选，均可不选）。开始菜单（`ReCraft` 文件夹里的 GUI 与命令行入口）、`.rcraft`
  工程关联、App Paths、默认应用能力登记、VC++ 运行时检查与卸载清理保持不变；静默安装改用
  `/VERYSILENT /LANG=chinesesimplified|english /DIR=... /TASKS=...`，旧 MSI 的
  `ADDTOPATH` / `DESKTOPSHORTCUT` / `CONTEXTMENU` 属性移除。0.3.0 及更早发布的是 MSI，装新包
  前先卸载旧 MSI（两套卸载登记不会互相接管）。`scripts/package.ps1` 的 `-NoMsi` /
  `-RequireMsi` 改名为 `-NoInstaller` / `-RequireInstaller`（旧名保留为别名），
  `scripts/verify-msi.ps1` 由 `scripts/verify-setup.ps1` 取代。

- **MCP 面板的工具清单跟随界面语言。** 面板里的工具描述现在按界面语言显示（新增
  `recraft_mcp::catalog_localized` / `description_zh`，26 个工具各有一份中文译文），
  `tools/list` 发给外部客户端与内置 agent 的仍是英文原文——描述是协议的线格式，不随 GUI 语言
  漂移。`catalog()` 仍是唯一来源：覆盖测试保证每个对外工具都有译文、表里也没有多余条目，参数名
  与 JSON 示例保持原样。gpui 面板已生效。

- **交叉引用按 IDA 分成两个窗口，方向列改成 IDA 的地址方向。** 以前 `X` 把一个地址的「引用进来」和
  「引用出去」拼进同一个 `xrefs to …` 窗口，方向列写的是进出（`向上` = 有人引用它、`向下` = 它引用了
  别人）。IDA 不是这样：`X`/`Ctrl+X` 只列 `xrefs to …`，`Ctrl+J` 另开 `xrefs from …`，两个窗口的
  Direction 列都表示**另一端相对「发问处」的位置**——另一端地址更低 = `Up`，更高 = `Down`，与反汇编
  行尾注释的 ↑/↓ 同一套约定，所以同一个窗口里 Up/Down 混排是正常的。反编译视图里按名字查尤其明显：
  IDA 对 `main` 里靠后的语句按 `X` 查 `puts` 时，前四次调用在光标之上读 `Up`、后三次调用在光标之下读
  `Down`（尽管它们都在 `puts` 之下）。现在照此实现：`X`（列表行菜单、Jump 菜单、命令面板同样是 `to`）
  只列引用进来的行；新增 `Ctrl+J` 与反汇编右键「引用出去（从该地址）」只列该地址自己发出的行；标题分别
  是 `交叉引用 <名字>` / `引用出去 <名字>`。方向以**光标所在处**（反编译里是光标所在语句的首条指令）为
  基准，没有光标位置时退回被查地址；局部变量的行同理（语句之上 = `Up`，之下 = `Down`）。实测（IDA）：
  `xrefs to main` 两行都是 `Down`（CRT 调用点与 `.pdata` 的 RUNTIME_FUNCTION 都在 main 之上），
  `xrefs to sub_1400017D0` 一行 `Up`（`main+57`）一行 `Down`（`.pdata`），`xrefs from` 一条
  `jl loc_140001060` 是 `Up`；ReCraft 对 `crackme_win_x64.exe` 里 `puts` 的 7 个调用点同样按光标分成
  6 行 `向上` + 1 行 `向下`（旧版是一片 `向上`）。光标所在的那条引用（行首画箭头的行）方向列不再写
  `向上`/`向下`，直接标 **`当前`**：方向由箭头和位置已经说明，写着只会重复。反汇编里 `Ctrl+J`
  （引用出去）打开的窗口同样每行标 `当前`——那些行正是光标这条指令发出的引用（`call`/`lea` 通常
  只有一行），不再显示它们相对自己的 `向上`/`向下`。

- **`.pdata` 条目成为函数的交叉引用，类型字母与地址写法按 IDA。** x64 的 `.pdata` 每个
  `RUNTIME_FUNCTION` 现在按 IDA 的做法记成一条“数据 → 函数入口”的引用：反汇编行尾会多
  `; DATA XREF: .pdata:…o`，`X` 的 `xrefs to <函数>` 里多一行 `.pdata:0000000140002500`、类型 `o`、
  文本 `RUNTIME_FUNCTION <rva puts, rva …, rva …>`（与 IDA 的 `xrefs to puts` 一致）。
  `recraft-format` 新增 `PdataEntry`（`Image::pdata_entries`，旧项目按 `#[serde(default)]` 的空表
  加载），`recraft-analysis` 在 `analyze` 收尾时把每个条目写成数据引用（范围重分析只替换范围内的
  起点，`.pdata` 条目在代码段之外，不会被误删）。同时把交叉引用的写法统一到 IDA：近调用的类型字母
  `c` → `p`（反汇编注释后缀一起变），地址列不再一律写 `main:loc_140001024`，改为 IDA 的
  `main+14`（有名字写名字、跳转目标写 `main:loc_…`、`.pdata` 这类数据写
  `.pdata:0000000140002500`）——与 core 里注释用的 `site_label` 共用一套拼写。

- **反编译器里每行的地址现在指向它真正打印的那条指令。** 以前结构化输出把 `if (…) {`、`}`、
  `break;`、`continue;`、`return …;` 这些结构行标在所在块的**入口地址**上，一段代码里好几行共用
  一个地址；现在 `BlockLift` 记下块的终止指令（新增 `term`），结构行用它、`loc_` 标签仍用块的入口。
  复制尾巴的几个文本处理（`split_shared_tail_into_branches`、`fold_sibling_tail_gotos`、
  `fold_terminal_tail_jumps`、`fold_return_tail_labels`、`fold_last_label_tails`）改成沿用被复制行
  自己的地址；`materialize_missing_labels` 改成插在「离目标地址最近」的那条语句前（行不再按地址
  单调，按文本顺序找会插错地方）。对读者的效果是 `X` 的「当前引用」箭头更准：crackme 语料 403 个
  调用点上从 94% 精确到 97.8%（另有 2 个多标）；剩下的 9 个是 `return sub_…();` 尾跳——分析侧本来
  就没记这类跳转 xref，不是行地址的问题。789 个 golden 快照、`lint`、`metrics` 全部不变。

### 修复

- **函数窗口按 IDA 固定列宽，窄面板不再挤掉函数名。** 函数名、段、偏移、长度分别固定为
  257 / 79 / 80 / 79 px，空间不足时先裁掉右侧列；列表增加独立的横向滚动条，表头随横向偏移
  移动，横向滚动后仍与内容对齐。新增窄宽回归测试。

- **反汇编列表的地址列不再紧贴左边的函数窗口。** 列表文字在窗格左侧统一留出 8 px 内边距，首列地址
  （以及标签行与注释行）与函数窗格边界之间有了和 IDA 类似的间隔；行底色仍铺满整个窗格，回归测试
  校验地址文字距行左缘恰为这段内边距且行宽不超出视图。

- **循环出口尾复制不再重复，反汇编立即数地址可以跟随。** 循环折叠前跳过循环出口标签的尾复制，
  折叠后只补回被延后的出口尾，`fold_loop_exit_gotos_to_break` 能跳过嵌套循环区间并识别循环后的
  单条 `goto` 出口；crackme `main` 的提示不再重复出现或提前返回，`strpbrk` 的末尾跳转内联为
  尾调用。反汇编双击或 Enter 跟随操作数改用解码器的数据操作数地址，覆盖直接 / RIP 相对内存、
  索引表基址与立即数地址（如 `push offset` 字符串地址），目标须落在映射段内。新增回归测试并
  刷新 crackme 两张 golden。

- **MCP 服务器窗口的端口输入框现在是完整的单行编辑框，编辑时也显示文本光标。** 此前只能末尾
  追加与退格，光标固定在末尾且看不到；现在可编辑状态下按光标位置绘制光标和选区：左右方向键、
  Home/End 移动（Ctrl+左右跳到首尾），Shift+方向键/Home/End 扩展选区，Ctrl+A 全选，点击定位、
  拖动选择、双击全选；Backspace/Delete 删除选区或光标两侧的数字，键入与粘贴在光标处插入并按
  数字、5 位与 65535 上限过滤；Ctrl+C/X/V 复制、剪切、粘贴，Ctrl+Z 撤销、Ctrl+Y（或 Ctrl+Shift+Z）
  重做。输入法组合串显示在光标处并按 UTF-16 选区提交，固定使用标准端口时仍为只读、不显示光标。

- **行尾注释输入框现在像 IDA 一样在视图正中弹出。** 实测 IDA：反汇编窗口（图形与文本两种视图）
  按 `;`、反编译窗口在语句行按 `/`，弹出的 `Please enter text` 对话框都在主窗正中（1920×1032 窗口下
  位于 (729,336)、462×352，中心 960,512）。此前 ReCraft 反汇编的注释条贴在列表顶部，反编译的注释条
  则是标题栏下撑满宽度的横条。现在两处的注释输入都改为居中于各自视图的 560 宽浮层，并像 IDA 的
  模态对话框一样挡住点击与滚轮，不再透到下面的行。反汇编的 `G`/`N` 与函数原型提示、反编译的
  `V` 栈变量改名条保持原位；新增居中与遮挡的回归测试。

- **打开「关于」后键盘焦点由卡片接管，不再是下层面板。** 此前帮助 → 关于只是画出居中的
  卡片和 45% 遮罩，焦点仍留在原面板上，F2/F5/F9 等快捷键、Tab 甚至点击都会继续驱动下层
  界面。现在打开时把焦点移到卡片并记住原控件，关闭（Esc、Enter、「关闭」按钮）后焦点归还
  （原控件已不在时回到外壳）；卡片打开期间其余按键被吞掉、Tab/Shift+Tab 不会走出去，
  遮罩同时挡住点击与滚轮，鼠标无法穿透到下面的面板。截图钩子 `RECRAFT_GPUI_ABOUT=1`
  走同一条打开路径。

- **反汇编窗口右键菜单的高亮项现在始终跟着鼠标所在项。** 菜单靠近底部被向上夹紧时，指针可能落在
  靠后的菜单项上，却仍高亮第一项；悬停到其他项时高亮也不会移动。现在按菜单实际弹出位置计算
  初始高亮行，鼠标移到哪一项就更新哪一项；按回车执行的也是当前高亮项。新增靠近底部弹出及悬停
  切换的回归测试。

- **中文输入法的候选窗现在贴着正在输入的输入框弹出。** 此前三处视图把透明 IME 覆盖层铺在整个视图上，
  `bounds_for_range` 只能返回整块面板的窗口坐标，候选窗因此漂到面板下沿（列表搜索时甚至落到窗外底部）。
  现在每个输入框在自己的文本区放置覆盖层并把自己的边界交给 `Window::handle_input`，候选窗以该输入框的
  边界为锚点：反汇编的 `G`/`N`/`;`/`Ctrl+P`、反编译的 `/`/`V`、各列表搜索框、字符串编辑条、AI 提问与
  设置字段、结构体表单字段均如此；MCP 端口字段同时接入同一套 IME 协议（仅接收数字，组合期显示拼音预览），
  独立窗口里的候选窗也贴着端口框。新增一个带聚焦框的探针测试断言不同输入框各自报告自己的边界，以及
  MCP 端口的中文组合/提交回归。

- **反汇编窗口的右键菜单现在贴着鼠标弹出。** 该菜单是反汇编视图自绘的绝对定位元素，却把
  `MouseDownEvent` 的窗口坐标直接当成面板内坐标，还额外加了 24px 横向偏移：菜单因此向右下
  漂移到离鼠标很远的位置（停靠在主区域时横坐标多出整个左侧面板宽度，纵坐标多出菜单栏、标签栏
  和行位置）。现在在预绘制时记录反汇编视图的窗口边界，弹出前把鼠标位置换算成面板内坐标并夹在
  视图边缘内；新增带偏移宿主窗口的回归测试，断言菜单左上角就在指针处。

- **所有可输入文本的窗口现在都支持中文输入法。** 反汇编的 `G`/`N`/`;`/`Ctrl+P`，反编译的 `/`/`V`，
  各列表的搜索框、字符串编辑条、AI 提问与设置表单、结构体表单此前都只用按键的 `key_char` 追加字符，
  没有给 GPUI 注册 `EntityInputHandler`，中文输入法的组合与提交无法进入窗口。现在三处视图实现该协议，
  并在绘制时为获得焦点的输入框登记 `Window::handle_input`：拼音等组合串作为预览显示在光标处而不写入
  草稿，选定候选后按 UTF-16 范围提交到对应的搜索/注释/变量名/表单字段；旧的 Enter/Esc/Backspace/Tab
  行为保持不变，直接键入的 ASCII 文字也改由同一条平台文本输入路径提交，不再逐字符拼接。
  新增反汇编、反编译与面板三条组合/提交回归测试。

- **反编译窗口按 `/` 写回的行尾注释现在会显示，重新编辑时会预填、清空后即删除。** 
  `/` 注释条和 `SetComment { kind: Pseudo }` 写回本来就能把注释存进工程并撤销，但 GPUI 的
  反编译视图只画反编译器原文，没有读取 pseudo 注释槽（旧 egui 视图的拼接逻辑在迁移时丢了），
  所以回车后看起来毫无变化。现在每次刷新/跳转都用一次范围查询读回当前函数的 pseudo 注释：
  第一行附在对应语句行尾，多行注释的续行对齐在 `//` 下方，输出中已没有对应地址的注释作为
  注释行排在函数末尾；注释随折叠隐藏、行号与折叠框跟着重排，`X`/双击/`V` 不会把注释里的
  字符串或 `var_XX` 当成代码目标。撤销/重做、重新进入函数（含分析缓存命中）、重启工程后
  都能重新读回；反汇编注释槽与反编译输出本身不变。新增拼接、预填/删除、折叠光标、注释内
  字面量防护以及工作区写回→撤销→重做的回归测试。

- **32 位 Delphi 安装包反编译：`start` 不再被资源区假指针截断，项目主块成为真正的 `main`，安装包里
  `start`/`main` 的伪代码不再含 `__asm`。** 函数指针扫描不再把 PE `.rsrc`（图标、清单、压缩载荷）
  里偶然等于代码地址的四字节窗口当成函数指针——此前它在 Inno Setup 安装包里制造 83 个候选，其中
  一个正好落在 `start` 中间，把入口函数截成 238 字节的残段；其余段里的指针候选也必须在 PE32 上
  通过代码形态验证（真实序言、跳板、短叶函数或有界 CFG 试走），不再把 Delphi 放在 `.text` 里的
  常量字符串、RTTI 和指针表当作函数，并让 178 个被假函数范围遮蔽的真函数重新被发现。现在识别 Delphi 的
  `mov eax, offset InitTable; call @InitExe` 入口后，把紧随调用的 SEH 主块拆成单独函数并命名为
  `main`；同时解析 `push continuation; ...; pop reg; jmp reg` 的栈式返回、把 32 位 `fs:`/`gs:` 访问
  提升为 `__readfsdword`/`__writefsdword`、把 `rep movsd` 提升为 `memcpy`、修正 32 位负位移被零扩展
  成 `0xffffff…` 的问题，并让每次调用消费待定栈参数、记住 x86 `[esp+n]` 的直接参数写入；连续且
  栈槽不再被复用的 SEH 安装序列折叠为一行 `__seh_push(handler)`。用
  `dist/recraft-v0.3.0-windows-x64-setup.exe` 实测：`start` 21 行 L2 0 条 `__asm`，`main` 311 行
  L2 0 条 `__asm`（基线 `start` 135 行里 5 条，且无 `main`）；函数 2250→2132、种子 625→330、
  inline asm 6697→2196、指令覆盖率 92.0%→96.5%、结构化率 94.6%→95.5%、goto 回退函数 122→95、
  lint 违反 17→7 且只剩原有函数。919 份 golden 全部通过，
  其中 32 位 x86 负位移修正更新了 corpus86 3 份、elf32 8 份快照；新增覆盖 `.rsrc` 假指针、Delphi
  main 拆分、栈式间接跳转、FS/GS、REP MOVS、负位移与未知标志分支的回归测试。

- **首次导入的自动分析不再在输出面板写成「重新分析…」。** `start_analysis` 原先同时服务
  「选项 → 重新分析」与导入后的自动分析，日志无条件写「重新分析…」，看起来像只打开了一次
  却分析了两遍。现在按触发来源区分文案：导入触发的自动分析写「自动分析…」/
  「Auto-analysing…」，菜单和状态栏右键的再次分析仍写「重新分析…」/「Re-analysing…」。
  新增回归断言覆盖两种来源的日志。

- **分析完成后函数窗口自动刷新，不再停在「正在分析… 请稍候。」。** 完成这一帧在
  `Shell::render` 开头消费了分析结果，Shell 状态栏已经显示「分析完成」，但函数窗口等
  `PaneView` 在绘制期间收到的 workspace 通知来不及重绘；原先只在这个任务仍在运行时请求
  动画帧，完成帧没有后续重绘，于是画面要等下一次鼠标或键盘输入才更新。现在
  `Workspace::poll_analysis` 返回这次是否消费到了结果，完成帧用
  `Window::on_next_frame` + `Window::refresh` 显式请求一次整窗重绘，函数列表、反汇编和
  字符串等视图会一起刷新。回归测试的帧循环改为交付渲染帧请求（`simulate_next_frame`），
  并断言完成后的下一帧函数窗口占位已经消失，不再靠额外手动 `render_frame` 掩盖问题。

- **导入自动分析时函数窗口和左下角状态栏都有反馈。** 函数窗口在分析运行且还没有函数行时显示
  「正在分析… 请稍候。」，不再只显示一行空的列表；左下角状态栏运行中显示「分析中… N.Ns」，
  完成后保留「分析完成：N 个函数 / M 条字符串（X ms）」，取消和失败也各有对应提示，直到下一次
  分析或切换工程。这样 crackme 这类几十毫秒就结束的分析也能看到结果，不会直接显示 `AU: 空闲`。
  另外修正了 `Shell::load_project` 换工程后没有重新订阅新 workspace 的问题：现在光标与分析
  状态变化都会触发状态栏重绘。新增回归测试 `functions_pane_shows_analysis_progress_without_rows`、
  `analysis_status_keeps_progress_and_completion_feedback`，并扩充了导入自动分析测试。

- **导入 PE/ELF 后自动分析，函数窗口不再为空。** GPUI 的导入路径只创建并打开工程，从不启动
  自动分析；egui 退役后，导入一个二进制会得到空的函数、名称和字符串列表，必须手动点
  「选项 → 重新分析」。现在导入成功后立即在后台运行分析（与 IDA 一致），函数窗口自动刷新；
  若同目录的 `.rcraft` 是旧版本导入留下的 0 函数工程，再次选取该二进制也会自动补跑分析。
  已经带有分析数据的工程保持原样。新增回归测试 `importing_a_binary_starts_analysis` 与
  `reopening_a_binary_fills_its_unanalysed_sibling_project`。

- **未打开工程时不再显示“示例数据”。** 空工作区以前仍生成 5000 行固定模板的假反汇编，
  状态栏左侧写“示例数据”，右侧还从这批假行里取光标，显示 `140000000: 48 8B 05 12 34 56… ·
  与十六进制视图同步`——而主视图早已是欢迎页。现在没有工程就是真正的空工作区
  （`Workspace::empty`），原先的 5000 行演示列表只保留在反汇编交互测试里当夹具；
  状态栏左侧显示“未打开工程” / “No project open”（渲染时按当前语言取字），右侧回退到
  版本号，不再出现假地址与十六进制同步提示。打开工程后的状态（项目路径、光标行）不变。
  同时把 `docs/UI.md` 里过时的欢迎页“导入 / 打开 / 示例”三个入口改成实际的“导入 / 打开”。

- **反编译视图也能查字符串的交叉引用了。** 光标停在含字符串字面量的行上按 `X`，以前
  什么也不会发生：伪代码视图只认方向键、`/`、`V` 与 Tab，`X`/`Ctrl+J` 只在反汇编里有绑定。现在
  按 IDA 的规则解析当前行：字面量经反编译器的 `literals` 表换成数据地址（`"Unknown exception"`
  → 它所在的 `.rdata`），`X` 列出对该字符串的引用，`Ctrl+J` 列出当前行自己的引用，双击直接跟到
  字符串数据；没有字面量的行仍按该行地址查。交叉引用窗口画在反汇编上，所以从反编译页发起时会
  同时抬起反汇编页。新增测试 `x_on_a_string_literal_raises_xrefs_to_its_data`、
  `x_on_a_row_without_a_literal_asks_about_the_row`、`ctrl_j_raises_xrefs_from_the_row`、
  `double_clicking_a_string_follows_its_data`，以及用 notepad 工程验证「行里的引号文本 → 数据
  地址 → 该行的引用」整条链路的 `decompiled_string_rows_carry_the_literal_data_address`。

- **交叉引用窗口支持鼠标操作。** `X` / `Ctrl+J` 打开的 `xrefs to …` / `xrefs from …`
  窗口以前只是画在反汇编上的一块浮层：行上没有任何鼠标处理，面板本身也没有 hitbox，点下去的事件
  径直落到下面的反汇编行——看上去窗口是亮的，点哪儿都是反汇编在换光标。现在窗口自己接管鼠标
  （`block_mouse_except_scroll`，滚轮仍可滚后面的列表）：单击选中该行，双击跟随并关闭窗口，
  标题栏右侧的 `×` 也能关闭；行有悬停高亮，正文与地址列的颜色改走主题，浅色
  主题下不再是看不清的浅灰字。顺带修正过滤后的行号映射：按 `1`/`2`/`3` 过滤后，高亮与回车跟随
  都按可见行计数，此前高亮会落在被过滤掉的行上。新增三个测试锁住「点行选中、双击跟随、点面板不
  透传、`×` 关闭、过滤后点击落在正确行」。

- **切到英文后不再剩下中文。** 语言开关以前只覆盖“一开始就本地化过”的那部分：
  反汇编状态栏、右键菜单与 `Ctrl+P` 命令面板、交叉引用窗口、快速输入条、函数/段/导入/导出/名称
  列表的空状态、结构体与 AI 设置表单、AI 侧栏按钮、MCP 面板的复制/保存提示、`X` 引用窗口标题、
  `X`/`Ctrl+J` 的日志、图形视图的节点标题与页头、伪代码标题与行尾注释提示、导入失败提示等，都还是
  写死的中文。现在这些文本都走 `i18n::pick` / `pick_owned`，并且语言开关会重建按语言缓存的分析
  结果（图形快照、伪代码标题）、重译状态栏里那几个“常驻”状态（`未启动`、`已就绪`、`示例数据` 等），
  再重绘停靠面板与列表，所以切换即时生效，不需要重开窗口。另外修掉一个启动期的错位：`gpui-state.json`
  里存的是英文时，停靠页签仍按中文初始化（共享语言单元一开始被写成 0），要切一次语言才对齐。

- **切换语言后不再残留“上一次渲染出来的字”。** 上一轮把面板文案接进了 `pick`，但有些文字是**存下来**
  再显示的：MCP 面板的 `未启动`/`已停止`/`正在监听 …`、AI 侧栏的 `AI：设置 …`/`就绪`/`思考中…`、
  Output 里的每一行日志、`X` 交叉引用窗口的标题、伪代码标题。它们记的是当时那种语言，切回来就露馅。
  现在这些状态改成值而不是字符串：`McpStatus`、`AiStatus` 各是一个枚举（渲染时才按当前语言出字），
  Output 每行存中英两份（`LogLine`，面板按语言取），交叉引用窗口在切换时按上次的查询重算标题，
  伪代码标题随 `reload` 重算。于是中→英、英→中都干净，历史日志也跟着当前语言显示。

## [0.3.0] - 2026-11-22

这一版把反汇编、数据区、列表窗口与图形视图按 IDA 的实机行为重做，并把行的构建从 UI 搬进
`recraft-core`：GUI、`recraft disasm` 与 MCP 的 `get_disassembly` 从此输出同一份列表，
`C`/`D`/`U`/`A` 也从「只写 flags」变成真正的 item 操作。反编译器补上 IDA 式的局部变量位置
注释与栈变量声明，导出窗格列出模块入口点（DLL 记作 `DllEntryPoint`），安装包新增「用 ReCraft
打开」右键动词，并修好 0.2.0 里静默失效的桌面快捷方式选项。

### 新增

- **导出窗格列出模块入口点，DLL 的入口按 IDA 叫 `DllEntryPoint`。** `recraft-format` 从 COFF
  `Characteristics` 读出 `IMAGE_FILE_DLL`（这个字段原本已解析、只是被丢掉），`Image` 新增
  `is_dll`（`#[serde(default)]`，旧项目的 `image_meta` 仍可读）；载入期为入口点写 IDA 的
  标签：DLL 写 `DllEntryPoint`、EXE 仍写 `start`，函数窗口、Names、反汇编标签、伪代码头与
  状态栏随之统一。导出表之后补一行模块自身入口点（对应 IDA 的 entry points 窗口），名字取自
  会话、用户改名后跟着变，排序照 IDA 的合成序号——入口点拿 VA 当序号，排在所有导出序号
  之后。旧项目打开时从存的映像头补出 `is_dll`，并把仍是旧 `start` 的 loader 名就地改成
  `DllEntryPoint`；真实符号名、用户改名与分析名都不动。IDA 实机对照：`dllmain64.dll` 的
  入口 0x180001324 读作 `DllEntryPoint`，`main64.exe` 的入口读作 `start`。

- **反编译视图的局部变量带 IDA 的位置注释，栈变量也进声明列表。** 寄存器局部在声明后写
  出生地（`uint64 v3; // rax`，统一对齐到第 50 列；注释取该值**第一个**定义所在的寄存器，
  在寄存器间复制的值只报出生地，调用结果算 `rax`，x86 写 32 位名 `// eax`）。栈槽同样声明：
  类型取发射器记录的真实访问宽度（1/2/4/8/16 字节），只被取地址或下标访问、没有直接读写的
  槽按栈布局间距声明成 `uint8 var_XX[N]`，注释写 `// [rsp+20h]`，前导证明了帧指针时补
  `[rbp-108h]`，x86 写 `esp`/`ebp`。只声明函数自己写入或取地址的槽——入栈实参（只读）与
  `push` 写出的出参区不声明，前导证明不了栈区大小时不猜。常量内联、只写局部清理、参数拷贝
  内联等清理 pass 照旧生效，直线回退路径同样带注释。

- **安装包支持右键“用 ReCraft 打开”（默认勾选）。** 安装选项页加第三个复选框
  `CONTEXTMENU`：勾选后在 `HKLM\Software\Classes\*\shell\ReCraft` 写一个经典 shell 谓词
  （`MUIVerb` 为“用 ReCraft 打开”、图标取 `recraft.exe`、`MultiSelectModel=Single`、命令
  `"[INSTALLFOLDER]recraft.exe" "%1"`），对任意文件类型生效，PE/ELF 样本与 `.rcraft` 工程
  都能直接打开；它只是并列的一个动词，不改默认打开方式，也不抢 `.exe`/`.dll` 的关联。静默
  安装用 `CONTEXTMENU=0` 不写。Windows 11 的经典动词收在“显示更多选项”里——新式右键菜单
  要打包的 `IExplorerCommand`，未签名 MSI 做不到，因此不做。`verify-msi.ps1` 的表断言
  21 → 24，并覆盖“关闭生效 / 默认安装后谓词指向已装 exe / 卸载后清除”。

- **反汇编的 `db` 字节带上 IDA 的字符注释。** 单字节 `db` 行在操作数后面写出它代表的
  字符（`db  3Dh ; =`），空格写成 `; ' '`（否则看不见），控制字节不加——和 IDA 一样，
  一段未定义/原始数据不用切到 Hex 就能读。注释属于指令行的一部分，所以 `Ctrl+C` 复制那
  一行时一并带上，注释列的对齐也照 IDA 的规则把超出的 xref 注释放到下一行。

- **被引用的未定义数据按 IDA 起名并打印类型注释。** 有 DATA XREF 的未定义字节在列表里显示成
  `unk_<addr>   db  3Dh ; =`，并像 IDA 一样在它上面打印一行 `; const char unk_<addr>[]`
  （用户按 `D` 定义过的字节改叫 `byte_<addr>`）。名字与操作数、交叉引用文本里已有的 `unk_`
  兜底一致；没人引用的字节仍然没有名字。屏幕上的行与 `Ctrl+C` 复制出的行是同一份文本。

- **列表行走进 `recraft-core`，`recraft disasm` 现在输出和 GUI 相同的列表。** 之前行构建只在
  `crates/recraft-ui` 里，CLI 只能线性反汇编，字符串、`db` 字节、`align`、`unk_` 名和类型注释
  一概看不到。现在 `Session::listing_rows` / `next_listing_row` / `step_listing` 是唯一实现
  （GUI 传入它解析好的字符串文本与反编译短字面量缓存，CLI/MCP 只传字符串表），CLI 与 MCP 的
  `get_disassembly` 逐行输出同一份列表：`; const char unk_…[]`、`unk_… db  3Dh ; =`、
  `; DATA XREF` 都对得上；CLI 的 `--count` 改为行数，JSON 增加
  `byte_char`/`type_comment`/`undefined`。`scripts/e2e.ps1` 全过。

### 变更

- **反汇编列表按 IDA View 排版，指令文本改成 IDA 的写法。** 地址列改成 `段名:16 位偏移`
  （`.text:0000000140001424`，无 `0x`）；指令列按「地址长度 + 17」定（`.text` 第 39 格、
  `.rdata` 第 40 格），注释列再右移 24 格，去掉列标题条——IDA 的列表没有表头。字节列默认
  关闭（`视图 → 显示字节`，等价 IDA 的 *Number of opcode bytes*，最多 8 字节），开关随布局
  持久化。立即数改成 `28h`/`0Ah`（0–9 仍用十进制）；`call`/`jmp`/`jcc` 与全局访存直接写
  符号名（`call sub_140001678`、`jnz short loc_140001483`、`mov cs:byte_140023B40, 1`），
  不再追加 `; 名字` 注释——实现是 iced 的 `SymbolResolver`（新增 `recraft_decode::Symbols`）
  加 `recraft-core` 的符号表（名字、函数起点、可映射区间，按项目修订缓存、编辑后失效）。
  行尾按 IDA 写 `; CODE XREF: sub_140001474+6↑j` / `; DATA XREF: .pdata:…↑o`，带 ↑/↓ 与
  c/j/o/r/w 类型字母，数据行也走同一条路径；函数入口上方画 `public <名字>`、`proc near` 与
  带地址的 `<名字>:`，函数末尾画 `endp`，当前行高亮只覆盖指令行。`recraft-cli disasm` 用
  同一套排版，CFG 块文本共用 `Session::listing_formatter()`，图里的指令文本与列表一致。

- **操作数指向数据项时写项名，字符串字面量胶在指令行尾。** IDA 写
  `lea rcx, aEnterFlag; "Enter flag: "`，ReCraft 之前只印裸地址 `lea rcx, [140018438h]`：
  `lea` 没有访问宽度，`Symbols::data(size = 0)` 直接放弃解析。现在 `recraft-decode` 新增
  `Insn::data_operand_addresses()`，立即数按 IDA 写成 `offset aUsage`，绝对内存操作数去掉
  方括号并补 `cs:`/`ds:` 段前缀（命名项同时去掉 iced 的 `byte ptr`），只有寄存器相对操作数
  保留方括号；`recraft-core` 按 IDA 的方式从引用落点解码字面量（ASCII + UTF-16LE），生成
  自动名与引号注释（超 39 格截断补 `...`，宽字符写 `u"…"`），无宽度访问用 `unk_` 兜底、
  字面量优先于 `dword_`/`qword_` 宽度命名。字面量走 `DisasmLine.literal`，不占注释列，
  绘画/复制/文本三处同源；只解码被引用的数据项（shell32 首屏 +230 ms → +45 ms）。CLI 与
  MCP 的 `disasm` 文本同样贴字面量，JSON 增 `literal` 字段。

### 修复

- **反汇编的 `C`/`D`/`U` 现在真的改列表（IDA 的 item 语义）。** 之前这三个键只往 `flags`
  写字节分类，而列表的每一行是从字符串表、反编译字面量缓存、xref 宽度和段权限**派生**出来的，
  从不读 `flags`，所以在字符串行上按 `U` 毫无反应。现在 `flags` 成为 item 表：`U` 把字节标成
  新的 `Undefined`（flags nibble 的 kind=3，旧项目里不会出现，无需迁移），该字节从所有派生来源
  里剔除，按 IDA 的样子显示成逐字节 `db 3Dh`；`C` 让数据段里的地址也反汇编（原来只有可执行段
  才解码）；`D` 让字节变成纯字节、不再按 xref 猜类型。`U` 在字符串上同时删掉该字符串项
  （Strings 窗口里一起消失），在函数入口上同时删掉函数——三项写进同一个命令批次，一次
  `Ctrl+Z` 全部回来。CLI 的 `mark` 增加 `undefined` 取值（只写分类，字符串表由 GUI 的 `U` 一并处理）。

- **`A` 现在真的创建/恢复字符串项（同一个 item 模型的另一半）。** 之前 `A` 只是把字节标成
  data：字符串是分析派生的，所以它造不出用户字符串，也拿不回被 `U` 藏掉的串。现在 `A` 对已有
  项只清掉"删除"标记（文本、长度、编码原样回来），对没有项的地址按 IDA 的规则量出从光标起的
  可打印、NUL 结尾的串，写进 `string` 表并打上用户位（`kind & 1<<16`，重新分析只重写派生行，
  所以用户串留着），同时把该范围标回 data——整批一次 `Ctrl+Z` 撤回。`DefineString` /
  `DeleteString` 进命令日志，所以 CLI/MCP 看到的是同一张表。

- **桌面快捷方式选项真的建快捷方式了。** MSI 的复选框只要关联属性非空就画成勾选，而组件
  只在 `属性 = 1` 时安装；0.2.0 把 `DESKTOPSHORTCUT` 的默认值写成 `0`，于是框看着是勾着的、
  条件却为假，快捷方式永远不建，只有静默安装显式传 `=1` 才生效——`verify-msi.ps1` 的静默
  安装检查因此一直没抓到。现在三个选项属性统一默认 `1`（`Secure="yes"` 保留：向导在 UI
  序列里设置，需传进提权后的 execute 序列），取消勾选即清空属性 = 不装。README / README.en /
  RELEASE 的默认值与静默参数同步为 `DESKTOPSHORTCUT=0`，并记下“写 0 会静默失效”这条坑；
  `verify-msi` 新增“默认值 = 1”断言与“选项属性不得默认 0”的守卫，默认安装场景改为断言
  桌面图标存在、卸载后移除。

- **Ctrl+滚轮在图形里真的缩放。** egui 把“缩放修饰键 + 滚轮”（Windows 上是 Ctrl）转成
  `zoom_delta` 而不是 `smooth_scroll_delta`，原来读后者的分支永远拿不到值，Ctrl+滚轮在图形里
  毫无反应。现在先读 `input.zoom_delta()` 用于缩放（仍以光标为锚点、10–400% 夹取），只有
  平台缩放修饰键不是 Ctrl 时才回落到 Ctrl+滚轮的滚动值；普通滚轮依旧是平移画布。

- **对话框出现即定格，交叉引用窗口不再逐帧长高。** 关掉 egui 窗口默认的 200 ms 淡入——IDA
  的对话框是立刻出现，淡入读起来像慢动作；交叉引用对话框的状态行与按钮从“跟在列表后 +
  36 px 魔数页脚”改成底部 `Panel` 页脚，列表只占剩余高度——此前内容比窗口高 3 px，egui 的
  `Resize` 于是每帧把窗口撑高 3 px。

- **最近打开列表的卡片能点开，路径也不再带 `\\?\`。** 卡片的点击区域原先挂在内部横向布局的
  response 上（egui 给 `Ui` 自己的 response 留的是 `Ui` 开始那一刻的控件槽位，排在内部所有
  控件之下），而标签默认可选中、自带点击感应，点击被名字/路径两个标签吃掉；改成在卡片
  `Frame` 结束后用显式 id 注册整张卡片（含内边距），整卡可点。`remember_recent` 改用
  `std::path::absolute`（不再 `canonicalize`）并加 `strip_verbatim` 兜底，欢迎页、标题栏与
  “已加载 …” 不再出现 verbatim 前缀；`load_recent` 读旧条目时同样剥前缀并按新拼写去重，
  磁盘上带 `\\?\` 的记录会在下一次打开项目时被整体重写。

### 界面

- **列表窗口按 IDA 的行光标语义工作，右键菜单补齐常用命令。** Functions / Strings / Imports /
  Exports / Names / Segments 六个列表：单击行内任意位置只移动行高亮（反汇编与伪代码留在
  原处），双击或回车才在反汇编里打开该行（视图关掉时重新停靠并聚焦）；列表有焦点时
  ↑/↓/PageUp/PageDown/Home/End 移动行光标并自动滚入视野，焦点在代码视图时这些键仍归代码
  视图；行改成整行命中与整行高亮。行右键菜单作用于右键那一行（行光标随之移动）：跳转到 /
  反编译该函数（仅 Functions）/ 改名…（预填该地址已存的符号名）/ 交叉引用（对行地址打开
  xrefs，不再借用反汇编光标）/ 复制该行 / 复制地址，命令统一经 `run_row_command` 先移动
  行光标、再按地址执行。

- **列表的列宽、翻页与底部状态条向 IDA 对齐。** 六个列表都改成 `ScrollArea::both` + 内容
  宽度（Functions 的名字/段、Exports 的 forwarder、Names 的名字、Imports 的 `module!api`
  按最宽一项撑开），列标题在滚动区之外绘制并按横向偏移跟随；PageUp/PageDown 改成按当前
  可见行数翻页（每次绘制把「视口高度 / 行高 + 行距」记进 `list_page`，原来的固定 20 行只
  留作面板还没画过时的兜底）；Strings / Names / Imports / Exports / Segments 底部补上
  `行 N / M` 状态条（面板底色 + 上边一条发丝线，行号跟随各自的行光标，过滤后按可见行
  计数）。顺带去掉了所有列表窗口的斑马纹——IDA 的列表不隔行着色，只靠行光标与 hover 标出
  当前行。

- **函数窗口补齐 IDA 的列与列头排序。** 列按 IDA 排：函数名 / 段 / 偏移 / 长度 / 局部变量 /
  参数 / 标志，列宽取「内容或标题」的较宽者、面板窄时横向滚动；点列标题排序、再点一次反向，
  箭头标在标题后，键盘行光标与 PageUp/PageDown 也按排序后的顺序走；标志列按 IDA 的字母
  顺序给 R（会返回）/ B（rbp 帧）/ T（有用户原型）。为此新增
  `recraft-analysis::function_shape`：从序言算 IDA 的 `frsize`（序言里的 push 数 +
  `sub rsp, N`）、是否用 rbp 帧、函数体内是否有 `ret`——crackme 上 `main=0x128`、
  `start=0x28`，与 IDA 的 `func_t.frsize` 实测值一致（单测按 IDA dump 钉住）。参数列
  取 0：IDA 的 `argsize` 来自函数类型，没有类型时它同样是 0（crackme 530/530、32 位 corpus
  27/28 实测为 0）。快速过滤也改成 IDA 的样子：默认隐藏，`Ctrl+F` 打开并把键盘交给它，
  `Esc` 清空并收起（`Esc` 同时认 key-up，中文输入法吞掉 key-down 时也能关）。

- **数据区按 IDA 的项显示。** 名字按 IDA 的规则从字面量派生（`a` + 最多 14 个 CamelCase
  字母，`aWrongFlagTryAg`；没有字母可取的短串用 `asc_<地址>`），直接画在地址与 `db` 之间，
  不再单独起一行标签；低于 Strings 最小长度但被引用的 NUL 结尾短串单独成项、行边界停在
  终止符；被引用的未定义数据一字节一行，操作数按 IDA 的 4 格字段右对齐（`db    0`、
  `db 0FFh`，首字符是字母时补前导 0）。对齐填充由行走本身判定（`padding_run`），行走与
  渲染共用同一判定，翻页/滚轮不会与绘制错位。字符串上方补 IDA 的类型注释
  `; const char <名字>[]`（只给命名串，`asc_…` 不带）；换行注释行左侧仍带地址；引用点标签
  用 `main:loc_140001130` 形式（引用处本身是跳转目标时优先写它自己的 `loc_` 标签，而不是
  `main+120`）；数据指令不再补助记符字段，`db` 与操作数之间只留一个空格。

- **数据项按引用宽度定型，字符串统一成转义字面量。** `.rdata` 里被 16 字节读取的表此前是
  16 行 `db 0FFh`，IDA 是一行 `xmmword_1400184C0 xmmword 0FFFF…h`：现在按引用指令访问该
  地址的宽度（2/4/8/16）定型，直接操作数（含 RIP 相对）与索引表基址
  （`[table + index*scale]`）都算引用，项宽决定助记符与名字前缀（`dw`/`word_`、
  `dd`/`dword_`、`dq`/`qword_`、`xmmword`/`xmmword_`），值是映射地址且该地址有名字时写
  `dq offset sub_…`、名字改用 IDA 的 `off_<地址>`；值按 IDA 写大写十六进制、`h` 后缀、
  首字符是字母时补前导 0（`0FFFFFFFFFFFFFFFFh`），全零写 `0`，行宽 = 项宽、行走与渲染
  共用同一判定。字符串不再对控制字符退回字节列表，一律转义字面量（`db 'Enter flag: ',0`、
  `db '\r\n',0`，其余不可打印字节写 `\xNN`）；`align` 按实际填的字节数写（`align 3`、
  `align 5`，原来写 2 的幂 `align 8`/`align 10h` 看不出填了几个字节），判定从 ≥4 字节放宽
  到 ≥3。用 `ida64 -A -S` 导出的 `.lst` 逐字符对照过：`asc_140018448`、`aWrongFlagTryAg`
  两行与 IDA 相同。

- **图形视图按 IDA 重做。** 基本块按流层自上而下排布（同层按前驱重心排序、整行居中，一层
  超过 4 块时换行，不再是一条横排长列），连线改成 IDA 的正交走线（块底边下出、横移、箭头
  进目标块顶边，回边与同层跳转绕右侧进目标块右边缘），块宽按指令文本收缩，阴影 + 1px
  边框 + 青色标题栏，当前指令改为灰底高亮（不再给整块描边），画布用 IDA 的浅蓝底。块内
  首行给被跳转到的块写 `loc_…:`（只被顺序落入的不写），标签行参与块宽高计算；块显示全部
  指令（去掉「最多 10 行 + … N more」的截断，长块就是一个高节点），只为当前可见的块/行
  排版文本，大函数不会因为全量文本把每帧的 galley 数量拖爆。块可左键拖到任意位置，偏移按
  (函数起始, 块起始) 记住——同一函数切走再切回来位置还在，不同函数里同地址的块互不影响；
  拖到右下时画布跟着长、拖回左上不产生负坐标，overview 按拖动后的位置重画。双击连线沿该
  边跳到目标块（命中按点到折线段的距离，6 px 内，箭头那段也算），双击块本身仍是切 Text。
  图不再包在滚动区里——整块面板就是画布，`graph_pan` 记图形左上角的屏幕位置，按住左键可
  任意方向平移（图比面板小时也能拖），滚轮上下、Shift+滚轮左右，只有指针在图内时才消费
  滚动；Ctrl+滚轮按「锚点内容不动」的 pan 公式缩放 10–400%，缩放按钮与 Fit 走同一套，Fit
  真正把整张图缩进面板（原来只是回到 100%），图例与缩放控件移到画布下方的状态条。保留
  「至少留一角在图内」的夹取，拖得再远也不会把图弄丢。

- **菜单按 IDA 语义整理。** 「选项」删掉与「AI 侧栏」重复的 AI 按钮（那个按钮只是把侧栏
  设为打开，侧栏已开时点它毫无反应），只剩分析 / 主题 / 提供商设置 / 语言；「AI 侧栏」开关
  移到「视图」菜单并改由 `F10` 开/关（F10 从“聚焦 AI 标签”改为直接开合侧栏）；「窗口」
  菜单不再复制视图的窗格列表，改列 dock 里真实打开的标签（含浮动窗口），勾选聚焦叶子的
  活动标签、点击切过去，空列表时不留孤立的分隔线。新增 `ensure_current_window`：
  egui_dock 只从点击里学习焦点，全新或刚恢复的桌面没有「当前窗口」，此时把焦点交给文档
  视图所在叶子（不改变已显示的标签），窗口菜单才有勾。

- **`G` 跳转对话框预填光标处地址。** IDA 的 Jump to address 打开时就把光标处地址填进输入
  框并全选：直接回车留在原地，输入即替换。现在按 `G`（菜单“跳转到地址”与命令面板走同一条
  Action 路径）用光标地址预填 `0x…` 并全选；对话框在前两帧各认领一次键盘焦点——egui 会
  丢弃新窗口首帧的焦点请求，只认领一次的话输入框打开后仍是未聚焦状态。顺带补上 `Esc`
  关闭（此前 `Esc` 只是让输入框失焦、对话框留着）。

## [0.2.0] - 2026-11-15

这一版把格式支持、反编译器、AI 与界面的主要缺口一起补上：新增 ELF32/ELF64 与 ARM64
（ELF/PE）分析，AArch64 解码器改用 capstone，解码层抽出与后端无关的 `DecodedInsn` 边界
（x86 输出逐字节不变）。反编译器补上按 ABI 恢复参数、栈槽按帧深度命名、单次拷贝内联、
早退分支与循环出口的结构化，`__asm` 收敛成带类型的 intrinsic（`__fastfail`、`__rdtsc`、
`__readgsqword`、`memset`）。字符串视图向 IDA 对齐并可原地编辑，内建 CRT 签名从 9 条扩到
43 条；MCP 支持多实例与有状态 HTTP 会话，AI 收成一个只读分析助手——GUI 与 CLI 同一实现，
可带着选中的伪代码/汇编追问。界面换成令牌化的现代外观、默认简体中文并去掉了顶部工具栏行，
安装包改为中文向导并带 PATH 与桌面快捷方式选项。

### 新增

- **中立解码抽象（ADR-015）：`DecodedInsn` 边界。** `recraft-decode` 新增与后端无关的
  `DecodedInsn`/`DecodedOperand` 与 `Insn::neutral()`：地址、长度、助记符、操作数
  （寄存器名/立即数/`base + index*scale + disp`/直接分支目标）与**隐式**读写寄存器
  （`InstructionInfoFactory`，`div rcx` 会如实报告读写 rax/rdx）。x86 lifter 仍用 iced 的
  类型化 API，输出逐字节不变；ADR-015 定下 ARM64 的解码器选型与回退点：先选 yaxpeax-arm
  （0BSD、纯 Rust），capstone 作为可回退备选（FFI 边界只在适配层），bad64 不选——本版后来
  就按这个回退点换成了 capstone（见修复节的「AArch64 解码器从 yaxpeax-arm 换成 capstone」）。
  附带 6 条单测与 DESIGN §5 的边界说明。

- **ARM64（AArch64）支持。** 解码走 capstone（C 库，FFI 只隔离在适配层），
  产出中立的 `DecodedInsn`；导入、反汇编、函数发现（ELF 符号表 / PE `.pdata` 的 8 字节
  ARM64 条目）、调用图、字符串与 L0 伪 C 全部打通。A64 lifter 覆盖整数运算、访存
  （含 `ldrb/strh/ldur` 等宽度变体与索引寻址）、移位/位域、条件选择（`cset/csel/csinc`）、
  `stp/ldp`、分支（`b`/`b.cond`/`cbz`/`tbz`/`tbnz`/`bl`/`ret`），并按 AAPCS64 还原调用实参。
  实测：Go 的 linux/arm64 样本 1904 函数 / 45417 指令 / 1954 调用边，前 100 个函数
  100/100 出非空伪 C、`__asm` 只占输出行 3.3%；抽 100 个函数与 `go tool objdump`
  逐指令比对 **100/100 一致**；`tests/golden/aarch64/` 32 份快照走「导入 → 分析 →
  反编译」全链路。PE-ARM64 用 `.pdata` 恢复函数范围，`tests/fixtures/aarch64/` 下的
  ELF/PE 夹具（6 KB / 1.5 KB）由 `scripts/make-aarch64-fixture.py` 与
  `scripts/make-arm64-pe-fixture.py` 生成。SIMD 的 `stp/ldp v`、`mrs`、`smulh`、`br`
  仍以 `__asm` 输出（约 3% 行）。

- **Help → About 改为真正的关于窗口。** 窗口里显示应用图标、版本、许可证与项目链接，
  替代此前只有一行文本的对话框。

- **分析助手可以带着“选中的那段”对话。** Decompile 里选中一段伪代码、或选中一条反汇编指令后，
  助手输入框下方出现「附带选中内容」（默认勾选）；发送时把选中文本作为围栏块（附行号与地址
  范围）拼在问题前面，并保留多轮追问的上下文，不用再把代码复制进问题。没有选中时提示行不出现。

- **栈变量可以手动改名。** Decompile 行右键「重命名变量…」（仅当该行含 `var_XX`）：名字存
  `var` 表、走命令总线，可撤销、重开保留，空名字恢复生成的槽名；L2 在局部量恢复后整 token
  替换，字段后缀与取地址都保留，L1 golden 形态不变。

- **分析助手的系统提示词可以改，内置中英文两套。** `ai-settings.json` 记 `prompt_language`
  与按 `"<语言>:agent"` 键的覆盖文本，语言与界面语言无关、默认英文；设置窗口的「系统提示词」
  区可以切换语言、查看/编辑、保存覆盖或恢复内置，空文本等于恢复。提示词参与缓存 key
  （system 已哈希），改文案不会命中旧答案。单测覆盖语言切换、覆盖优先级、清空恢复、设置文件
  往返、缓存 key 变化与请求里实际携带的系统提示。

- **内置 CRT 签名从 9 条扩到 43 条，`.map` 逐地址校验零误报。** 覆盖 MSVC 静态 CRT 的启动
  （`mainCRTStartup`、`__scrt_common_main_seh`）、异常与 RTC（`__C_specific_handler`、
  `__CxxFrameHandler3`、`_CxxThrowException`、`_RTC_Initialize`）、内存与字符串
  （`malloc`/`free`/`calloc`、`memcpy`/`memset`、`strchr`/`strrchr`/`strcpy_s`/`strncpy_s`）、
  文件与进程（`fclose`、`exit`/`abort`、`atexit`/`_onexit`、`qsort`）等。签名由项目钉住的
  MSVC crackme 构建的 `crackme.map` 生成（`dump_builtin_signatures` 可重生成，`_RTC_Terminate`
  等与同族函数头部完全相同或只是 `call`+填充的条目被有意排除）。crackme 的自动命名从 10 个
  函数升到 43 个，`main` 的 `sub_` 引用 17 → 2；`notepad.exe`（同族 CRT 的系统二进制）命中
  `atexit`/`__security_init_cookie`/`__report_gsfailure`/`_RTC_Initialize`/`__GSHandlerCheck`
  共 6 个，启动识别另给出 `WinMain`，说明匹配不是撞字节。新增两个单测：用 `.map` 逐地址断言
  “签名只命名该命名的函数”（杜绝误报），以及拒绝重复 pattern（否则名字取决于 JSON 顺序）。

- **字符串视图可以编辑。** 字符串是从镜像重建的派生数据，遇到链接器把数据表紧贴在字面量之前时
  （crackme 的 `enc[31]` 是 `'O'`，于是 42 个 `=` 被列成 `O====…`）用户没有办法修正。现在字符串
  右键菜单提供「编辑字符串」「删除该字符串」「恢复默认」：编辑替换列表与读工具里的显示文本，
  删除把该行移出列表，恢复清掉两者。覆盖写进新的 `string_override` 表（schema v5），属于
  **用户数据**，重新分析与重建字符串后依然保留；它走命令总线，所以 `Ctrl+Z`/`Ctrl+Y` 可撤销重做，
  MCP 的 `list_strings` 与 CLI 的 `strings` 看到的也是修正后的文本。反编译器仍按真实字节工作
  （字面量的含义不随注记改变），789 张 golden 不受影响。

- **MCP 的 HTTP 传输改为有状态会话，一次配置即可打开任意程序。** `serve-mcp --http` 现在
  可以不带项目启动：`initialize` 创建一个 `Mcp-Session-Id` 会话，会话内维护自己的实例注册表，
  `open_program`/`use_instance`/`close_instance` 在 HTTP 下也可用，`DELETE /mcp` 关闭会话；
  不带会话头的简单客户端共用一个 default 会话。会话 30 分钟空闲回收，最多 16 个，同一会话的
  调用串行、不同会话与 `/health` 不受影响。OpenCode 等远程客户端因此不再需要为每个样本重启
  一个服务；stdio 的空注册表形态保持不变。

- **MCP 写工具支持乐观并发检查。** `rename`/`set_comment`/`set_prototype`/`apply_type`/
  `define_function` 新增可选 `expected_previous`：字符串要求当前值完全相等，`null` 要求当前
  没有值，省略则跳过。比较和写入在同一个 immediate 事务里完成，后到的客户端得到
  `stale write: … expected previous …, found …; re-read and retry`，不会静默覆盖别人的编辑。

- **GUI 自动刷新外部改动。** GUI 轮询当前项目的 `PRAGMA data_version`（只对**其它连接**的提交
  变化），MCP/CLI/第二个 GUI 写入后把函数、字符串、导入、反汇编、伪代码与 CFG 标脏并在下一帧
  重载，不再需要关闭重开项目；GUI 自己的写入不会触发刷新。`Session::data_version` 与
  `Session::execute_guarded` 是这套机制在核心层的入口。

- **OpenCode 文档以“一次配置、运行时打开”为主路径。** `docs/MCP.md` 的启动与客户端章节改为
  先给空注册表的 `serve-mcp` 配置（`--write` 单独说明），固定项目作为可选形态；HTTP 章节补
  会话头、`DELETE`、会话隔离与回收，写工具章节补 `expected_previous`。

- **反编译视图可直接加注释。** 伪代码视图支持伪代码注释：光标所在行按 `/`（`;` 也接受，沿用
  全局注释键）弹出“伪代码注释”对话框，支持多行（`Ctrl+Enter` 或 OK 提交），空文本删除。注释以
  `code  // …` 追加在被注释行**末尾**（与反汇编的注释列同一形态），多行注释的后续行紧跟其下、
  与 `//` 对齐；单击该行仍同步反汇编，双击不会把注释里的函数名或字符串当成跳转目标。注释按地址
  存进 `comment` 表的新槽位 `pseudo`（`kind = 3`），与反汇编注释分开保存，像 IDA 一样两套注释
  互不串台；随项目持久化、可 undo/redo，重新反编译后按地址回到原行，地址已不在输出里的注释
  作为“孤立注释”以 `//` 行排在末尾（IDA 的做法）。`comment`/`uncomment` 命令新增
  `--kind pseudo`，批次脚本与 MCP `set_comment` 的 `kind` 也接受 `pseudo`；反编译文本、lint 与
  golden 快照不受影响（注释只属于视图层）。

- **没有精确函数表时的序言回退。** PE32 没有 `.pdata`，此前只靠导出、入口、调用目标和数据
  指针播种，于是 DecBench 里 5 个 PE32 目标（`bin_150/158/198/213/222.exe`）漏掉了那些不被
  直接调用、也没有任何指针指向的函数（`0x4033b0` 是作为立即数传给线程创建 API 的线程例程，
  `0x4013d1` 是链接器留下的无引用代码）。`recraft-analysis` 现在在递归下降收敛后扫描仍未
  覆盖的可执行区间，只在「`ret`/`jmp` 或对齐填充之后」接受 `push` 被调用者保存寄存器、
  无帧 `sub esp, imm`、`lea esp, [esp-…]`、热补丁 `mov edi, edi` 这类序言，并用一次试探性
  CFG 遍历确认它确实解出一段指令（到达 `ret`，或长到不像数据巧合）；多字节 NOP
  （`lea esi, [esi]`、`xchg ax, ax`）按填充处理。回退只在镜像没有精确函数表时启用（PE32、
  剥离符号的 ELF），`.pdata`/`.pclntab`/`.symtab` 存在时不跑，因此 notepad/crackme/corpus/
  corpus86/go 的 789 张 golden 零 diff、lint 0 findings。`analyze` 新增
  `from prologues: N` 统计。DecBench sample-set 的 PE32 产出从 3/8 升到 **8/8**，合计
  **166/166**（不做 ARM32 时的上限）。

- **Rust 语料样本与门禁。** 新增 `corpus/rust/lib.rs`（`cdylib`）与 `corpus/build-rust.ps1`；
  `corpus/build-linux.sh` 在装了 rustc 时另出 `libcorpus-rust.so`。样本补齐只有 Rust 二进制
  才有的形制：panic/unwind 机制、trait object 的 vtable 动态派发、捕获环境闭包、`format!`
  背后的 `core::fmt` 单态化、同一泛型的两个实例。PE 版靠 `#[no_mangle]` 导出表命名
  （346 个函数、结构化 86.1%、覆盖率 97.4%、lint 0 findings）；ELF 版保留 `.symtab`
  （618 个函数、结构化 84.0%、覆盖率 98.0%），`corpus_rust::…` 这类 legacy 名称走
  demangle（哈希后缀被去掉），由
  `the_rust_elf_corpus_demangles_legacy_names` 与 Linux CI 的名称断言守着。Windows/Linux
  两个 CI 任务各加一段语料门禁（metrics 下限 + lint）；两版都**不提交 golden 快照**——
  rustc 版本在 CI 镜像上会漂，字节级快照会变成噪声。

- **ELF32（i386）支持。** `recraft-format` 的 ELF 加载器现在同时接受 `ELFCLASS32` 与
  `ELFCLASS64`：32 位的 ELF 头/程序头/节头/符号表/动态表按各自的字段偏移与宽度读取，导入
  同时识别 x86-64 的 `SHT_RELA`（`.rela.plt`/`.rela.dyn`）与 i386 的 `SHT_REL`
  （`.rel.plt`/`.rel.dyn`，`r_info` 低 8 位是类型、高 24 位是符号），重定位类型沿用两者
  同号的 `JUMP_SLOT`/`GLOB_DAT`/绝对字。`.eh_frame` 的 `DW_EH_PE_absptr` 与 DWARF 行表按
  4 字节地址解析；`meta.format` 记为 `elf32`，`info` 显示 `ELF32 (x86)`。反编译复用既有
  x86 路径（栈参数 `[esp+N]`、`__cdecl`/`__stdcall`、32 位常量折叠），新增
  `CallAbi::SysV32`（无寄存器实参）与 i386 PLT 桩识别（PIC 的 `jmp [ebx+disp]`、非 PIE 的
  绝对 `jmp [disp]`，`ebx` 取 `.got.plt`/`.got`），`call puts@plt` 现在渲染成 `puts(...)`。
  语料：`corpus/build-linux.sh` 在有 32 位 libc 时增编 `libcorpus32.so`（含剥离版），
  `tests/golden/elf32/` 55 张快照；Linux CI 增加 ELF32 门禁。真实样例（gcc 13 `-m32` 的
  PIE / 非 PIE / 共享库 / 剥离二进制、Go 386 静态二进制）实测 lint 全绿、结构化 98%。
  顺手修掉三处缺陷：符号范围探到未映射字节时的越界读、`.plt.got` 桩区间越过节尾并吞掉
  下一节开头、`__x86.get_pc_thunk.bx` 这类带点符号的后缀被当成寄存器改名。

- **真实 crackme 夹具现在也能编成 ELF。** `corpus/real/crackme/build-linux.sh` 用宿主 gcc
  `-O2` 把同一份 `src/crackme.c` 编成动态 PIE（不 strip，`.symtab` 仍命名 `main`；`-O2` 下
  GCC 会把 `verify` 内联进 `main`），`--snapshots` 可生成仅在本机使用的
  `tests/golden/crackme-elf/`。`cargo test -p recraft-decompile --lib real_crackme` 新增两个
  ELF 用例：全量 lint（L1+L2）、结构化率 >80% 与覆盖率 >90% 的下限、存在本地快照时做对比；
  Linux CI 任务会先构建再跑。构建产物缺失时测试打印 `skipping:` 提示后跳过
  （`-- --nocapture` 可见），PE 侧原有的静默跳过也一并补上了提示。

- **ELF 的 PLT 调用按导入名渲染，并按 SysV 恢复实参。** 新增 `recraft-core::plt`：扫描
  `.plt`/`.plt.got`/`.plt.sec` 里的 `jmp [rip+got]` 桩，得到「桩地址 → 导入函数」表。
  反编译时直接调用桩的 `call` 现在打印成 `puts("…")`、`fgets(&var_0, 0x100, stdin)`、
  `__printf_chk(2, "Enter flag: ")` 这样的形式，而不是 `sub_10b0()`；x64 的实参寄存器
  按格式切换（ELF 用 SysV 的 `rdi/rsi/rdx/rcx/r8/r9`，PE 仍是 `rcx/rdx/r8/r9`），
  调用前的寄存器准备行也随之并入实参。`.plt.sec` 的每个桩各自成为 16 字节函数并命名为
  `<导入名>_plt`（如 `puts_plt`），不再把整段 `.plt.sec` 并成一个函数。PE 的
  `call [IAT]` 路径不变，789 张 PE 快照零 diff。已知限制：`.rela.plt` 指向本文件
  已定义符号的 canonical PLT（`-fPIC` C++ 常见）还没有按本地符号命名，仍显示为
  `sub_<addr>`；这类桩本身已拆成 16 字节函数。

- **无帧指针的 ELF 栈帧可以还原了。** GCC/Clang 的 x64 默认省略帧指针（`rbp` 被当通用
  寄存器用，如循环计数器），此前 L2 会把 `buf`/`buf[i]` 这类 `rsp` 相对访问留成裸 `rsp`，
  变量重建再把它变成未赋值的 `vN`。现在把 `mov reg, rsp` 的别名寄存器也当作帧基址
  （优先 `rbp`，没有则取第一个非 `rsp` 别名），`rsp + index` 的无位移寻址渲染成
  `*(u8*)(&var_0 + i)`，局部数组按栈槽命名；`rsp` 与只在入口读取的寄存器保持寄存器名，
  不再凭空生成本地变量。Linux 版 crackme 现在读作 `fgets(&var_0, 0x100, stdin)`、
  `strpbrk(&var_0, "\r\n")`、`strlen(&var_0)`。

- **低地址字符串与 `.rodata` 短字面量。** 字面量识别不再假设 PE 的 `> 0x10000` 绝对地址：
  地址常量按镜像基址 + 镜像大小过滤，ELF（基址 0）的 `0x2008` 这类字符串也能映射；
  不在字符串表里的短字面量从 PE `.rdata` / ELF `.rodata` 直接读取，因此 `"\r\n"`、
  `"C_CR4CK_ME_2024!"` 都能显示。

- **MCP 多实例：不再绑定单个项目。** `serve-mcp` 的项目参数现在可选（省略即空注册表，
  由客户端调用 `open_program`），并新增一组注册表工具：`open_program`（导入 PE/ELF 二进制
  或打开已有 `.rcraft`，默认把数据库放到用户目录 `%LOCALAPPDATA%\ReCraft\projects`，按二进制
  路径哈希命名，重复打开复用原项目并自动分析）、`list_instances`（id/路径/格式/架构/入口/
  函数与字符串数/是否活动）、`use_instance`、`save_project`（WAL checkpoint + `VACUUM INTO`
  一致副本，默认目标为用户目录，拒绝覆盖已有文件）与 `close_instance`。其余工具都接受可选
  `instance` 参数，指定实例即切换活动实例；资源 URI 带实例 id，`resources/list` 列出全部实例。
  多实例只在 stdio 成立（HTTP 无状态，每请求一个 Session，注册表工具会明确拒绝）。
  `get_metadata` 现在按项目的真实格式/架构回报（ELF 不再误报 `pe32`/`x86-64`）。

- **安装包可用性。** 安装向导改为中文：WixUI 自带 zh-cn，自有字符串在
  `packaging/wix/zh-CN.wxl`；`scripts/package.ps1` 新增 `-Culture`（默认 zh-CN，
  `en-US` 用 `packaging/wix/en-US.wxl`），MSI 的 `Language`/`Codepage` 跟着切到 2052/936
  或 1033/1252。目录页之后新增“安装选项”页（PATH 默认勾选、桌面快捷方式默认不勾）：把
  `recraft-cli` 加入系统 PATH、创建桌面快捷方式；静默安装用 `ADDTOPATH=0` /
  `DESKTOPSHORTCUT=1`。新增开始菜单“ReCraft 命令行”（在安装目录
  打开 cmd），`recraft-cli.exe` 补上 App Paths（`Win+R` 可直接启动）；新增 Capabilities +
  RegisteredApplications，ReCraft 出现在“设置 → 默认应用”。安装文档补充“卸载不删除
  `%LOCALAPPDATA%\ReCraft`”的说明；`scripts/verify-msi.ps1` 的结构断言扩到 21 项，完整流程
  增加 PATH/桌面快捷方式/App Paths/Capabilities/卸载清理检查。

- **ELF64（x86-64）支持。** `recraft-format` 新增 ELF 加载器：ELF/程序头/节表、`.dynsym` +
  `.symtab`、`PT_DYNAMIC`（SONAME、`DT_NEEDED`）、GOT/PLT 重定位（`R_X86_64_JUMP_SLOT`、
  `GLOB_DAT`）→ 导入表、`.eh_frame` FDE 与符号大小 → 函数范围，符号名直接进入名字表。
  `import` 与 GUI 拖放按魔术字自动识别，`info` 显示 `ELF64 (x64)`，`Session` 记录
  `format=elf64` / `arch=x64`。`cargo test -p recraft-decompile --test elf_smoke` 用合成的
  ELF 跑通 import → analyze → decompile → lint（`main` 读作 `return 1;`），不依赖 Linux
  工具链。已知限制：仅 ELF64 小端 x86-64（ARM64 随 ARM64 lifter）、不解析 DWARF/IFUNC/
  符号版本、`.symtab` 是主要命名来源（stripped 二进制靠 `.eh_frame` 划范围）。

- **Linux ELF 语料与门禁。** `corpus/linux/functions.c` 是同一组形状的可移植 C 样本
  （30 个导出函数，外加 `printf`/`malloc`/`memcpy`/`getenv` 等真实 libc 调用，因此能看到
  PLT/GOT 重定位），`corpus/build-linux.sh` 用 `gcc -O2` 打成 `libcorpus.so` 并产出
  `strip --strip-all` 的副本。CI 的 Linux 作业现在会：编译语料 → 跑可移植 crate 的测试
  （含 ELF 的 lint 门禁与 stripped 二进制的 `.eh_frame` 函数发现）→ 生成/校验 ELF golden。
  API 行为分类补了 POSIX 对应项（`ptrace`、`fork`/`exec`、`dlopen`、`fopen`/`opendir`、
  `mmap`、`pthread_*`、OpenSSL）。

- **Linux API 行为分类补齐。** 分类表新增裸描述符调用：`open`/`openat`/`read`/`write`/
  `pread`/`close`/`stat`/`ftruncate` 等按**整名精确匹配**（子串匹配会把 `OpenProcess`、
  `ReadFile` 误判成文件操作），并忽略 `@GLIBC_2.2.5` 这类版本后缀；另补 `dlsym`/`dlclose`、
  `mprotect`、`brk`/`sbrk`、`clone`。`/proc` 读取单独做路径分类：`/proc/self/*` →
  anti-analysis、`/proc/<pid>/{maps,mem,status,fd,…}` → process、`/proc/net/*` → network、
  其余 `/proc/*` → file。`ai triage` 新增 `paths_by_category` 和每个可疑函数的 `paths`，
  `/proc` 字面量会按数据引用记到具体函数上并参与可疑度加权。新增
  `corpus/linux/behaviors.c`（open/write、socket/connect、ptrace、dlopen、三种 `/proc`
  读取）作为回归样本，由 `build-linux.sh` 构建，`recraft-ai` 的 ELF triage 测试用它验证
  API 与路径标签都非空。

- **DWARF 行号表。** 新增 `recraft-format/src/dwarf.rs`：解析 `.debug_line`（DWARF 2–5，含
  v5 的 directory/file 表与 `.debug_line_str` 间接字符串），得到按地址排序的 `file:line`
  行。`Image` 增加 `debug_lines`（serde default，旧项目照常打开），ELF 加载器自动读取；
  `recraft-cli lines <project> [--addr] [--json]` 打印映射。ELF 语料新增 `-g` 构建
  （`libcorpus-debug.so`），CI 的 Linux 作业验证行表能指回 `functions.c`。
  类型信息（`.debug_info`）未做——行表只给位置，不给类型。

- **DecBench 对照可用。** 新增 `recraft-cli decbench <kit> -o <dir>`：读 DecBench 评测套件的
  `functions.json`，逐二进制 import/analyze 后按目标地址渲染 L2 伪 C，写成套件要求的
  `results/<bin>.c` + `results.json`。sample-set（223 个二进制、250 个函数）实测 161 个
  二进制/函数产出（11-09 首跑为 147，ELF64 现为 158/158 全覆盖）、`package.py` 校验通过，
  耗时约 168 秒（debug 构建）；指标含义、实测数字与差距见 `docs/DECBENCH.md`。

- **Itanium C++ 名字可读了。** `recraft-common::demangle` 在 MSVC 与 Rust 之后新增 Itanium
  ABI 分支（`cpp_demangle`，MIT/Apache）：ELF 上的 `_Z…`、Mach-O 的 `__Z…` 现在显示为
  `recraft::square(int)` 这样的名字，并随符号名进入名字表。配套加了
  `corpus/linux/functions.cpp`（命名空间、类方法、重载、模板）与 CI 的 C++ 语料门禁
  （`tests/golden/elf-cpp`）。

- **字符串视图向 IDA 对齐，最短长度可配置。** `隐藏头部/节名` 收窄为 `隐藏头部字符串`：只隐藏
  `HEADER` 段里的 DOS stub 与节表字节（IDA 不把 PE 头部装进任何段，`is_loaded(IMAGE_BASE)
  == 0`，这类字符串在 IDA 的列表里根本不存在），`.rdata` 里的 `.text$mn`/`.CRT$XCA`/`.xdata`
  等节名不再隐藏——IDA 8.3 的列表照列它们，而点前缀通配还会误伤 `.tar`/`.exe`/`.gitignore`/
  `../action.c` 与 ELF 正则里的 `.^$?*+|[({`（实测 134 462 条字符串里点前缀规则隐藏 384 条，
  其中 272 条被代码引用）。`Strings → 设置…`（对应 IDA 的 *Setup…*）新增 `最短长度` 与 `重建`：
  长度按字符计、不含终止符，存进项目 `meta`（`strings.min_len`），重建在后台线程重新抽取并写回，
  列表与伪代码里的字面量一起刷新；`analyze --min-string-len N` 使用同一设置。

### 变更

- **AI 只剩一个功能：分析助手；CLI 与界面完全一致。** GUI 侧栏曾经是一排按钮（解释 / 深挖 /
  润色 / 重新润色 / 查询数据库 / 建议命名 / 应用 / 清空 + 变量命名结果 + 思考模式），CLI 的
  `recraft ai` 又有 11 个子命令（explain / suggest / triage / apply / query / polish / prompt /
  provider / ask / eval / eval-names）——同一件事有三四种做法，两边还各有一套。收成一个：

  - **GUI**：侧栏只剩「分析助手」卡片（问题输入 / 分析 / 新对话 / 附带选中内容 / 工具调用轨迹
    / 流式答案 / 可点地址）。
  - **CLI**：只剩 `ai ask <project> "问题" [--json] [--rounds N]` 与 `ai provider`——同一个
    agent、同样的 13 个只读工具、同样的轮数上限（`AGENT_MAX_ROUNDS=10`）。`--llm` / `--out` /
    `--yes` 这套“离线证据 → propose → apply”的开关随之消失。

  删掉的入口与原因：
  - **解释**：问 Agent 即可，还会顺带给出调用者与数据引用。
  - **润色 / 重新润色**：只显示、从不写回，等于把伪代码复制到任意聊天窗口，还带一套会话缓存与
    状态机。
  - **离线查询（`ai query`）**：只有 urls / api callers / text 四种意图，被 Agent 严格覆盖。
  - **批量命名建议（`ai suggest` + `ai apply`）**：32 个候选一次性交给模型，结果是一屏看不出来
    该不该应用的名字——启发式回退名（`network_1400012dc`，只是“类别 + 地址”）与模型名混排，
    置信度还能到 0.9 把回退名顶到 0.7 的模型名前面；review 成本高于直接在 Functions 里按 `N`
    改名。改名仍可手工做，或走 MCP 的写工具。
  - **样本初筛（`ai triage`）**：问助手“这个样本可疑在哪”即可。
  - **AI 变量命名**：栈槽证据弱、收益低。
  - **「深挖」按钮**：只是把当前函数名/地址预填成问题，模型照样要自己找调用者；直接问
    “sub_1400xxxx 做了什么”即可。
  - **思考模式开关**：它只作用于“一次请求直答”的解释/润色/命名（`PromptRequest::with_thinking`），
    助手的工具循环自己组装请求、从不带 thinking 标志，留着等于一个不起作用的开关。
  - **结果缓存 / 审计日志 / prompt 评测 / 命名基准**：都是给直答类功能或批量命名服务的，没有
    调用方。

  `recraft-ai` 随之只剩助手路径：删除 `explain` / `suggest_names` / `triage` / `Proposal` 与
  `apply_proposals` / `answer_query` / 三个直答 prompt 构建器 / `redact` / `PromptCache` /
  `AuditLog` / `eval` / `eval_names` / `tests/prompt_eval.rs`，`PromptKind` 收成单变体 `Agent`
  （`ai-settings.json` 里旧的 `en:explain` 之类键仍能加载，新键 `en:agent` 生效），并去掉不再
  使用的 `recraft-decompile` 依赖。`crates/recraft-ai/src` 从 **6459 行降到 3173 行**，
  `crates/recraft-ui/src/app.rs` 净减 **1512 行**，两域各删约 58 条 i18n 消息。

  脚本与 CI 同步：删掉 `scripts/ai-cache-smoke.ps1`、`ai-polish-mock.ps1`、`ai_mock_server.py`
  和 CI 里的缓存冒烟步骤；`e2e.ps1` 改为断言“未配置 provider 时 `ai ask` 拒绝执行”，
  `demo.ps1` 第 7 步改成一次真实提问。`docs/AI.md` 重写为「一个助手 + provider + 系统提示词 +
  限制」，README / DEMO / FAQ / DESIGN 同步。UI 138 个、AI 44 个单测全绿。

- **参数恢复跟随 ABI。** `ArgNames` 记录整数参数寄存器表（Win64：rcx/rdx/r8/r9；ELF64：
  rdi/rsi/rdx/rcx/r8/r9），`signature()`/`slot_of()`/`count()`/补中间参数全部按这张表走。
  之前是 Win64 常量硬编码，ELF64 函数即使读了 `rdi` 也恢复成 `void`。同时识别优化构建的
  入口栈溢出（`mov [rbp-0x18], rdi`）：入口前 8 条里出现“把参数寄存器存进栈槽”即视为入参。
  效果：ELF64 的 `verify` 变为 `int32 verify(int64 arg1)`，PE 的 `sub_140001fcc` 也拿到 `arg1`。

- **`fs:` 段读取渲染成 `__readfsqword`。** SysV 的栈 canary 在 `fs:0x28`（PE 在 `gs:0x28`），
  此前只认 `gs`，Linux ELF 的 `mov rax, fs:[0x28]` 整条落进 `__asm`。现在按段前缀分派到
  同一个 lifter，新增 `Builtin::ReadFsqword`。

- **新装默认简体中文。** `Lang` 的默认值从英文改为简中（`#[default] Zh`），
  `ReCraftApp::default()` 改用 `Lang::default()`，因此首次启动、以及 `layout.json` 里缺
  `lang` 字段时界面是中文（产品与文档本来就是中文优先）。已切换过语言的用户不受影响：
  `layout.json` 里保存的选择仍然优先；英文照旧在 Options 菜单 / 命令面板里一键切回。
  `DESIGN §8.4`、README 双语表述同步更新，新增单测
  `a_fresh_install_starts_in_simplified_chinese` 钉住默认值。

- **应用图标保持 v1。** 这一版试过两轮重设计（v2「字母 + 扫描线」、v3「按尺寸双变体」），
  比较后认为都不如原版，最终恢复 v1：六边形里的几何 R、六个电路节点与一条走线、深海底
  渐变底（`#071B26 → #0C3A46`）+ 薄荷青光晕。`assets/generate_icon.py` 为 v1 版本
  （Pillow + numpy，重跑逐字节可复现），ICO 仍是 16/24/32/48/64/128/256 七帧；exe 内嵌
  图标与 ICO 32px 帧逐像素一致（maxdiff 0）。安装器向导 art 用 v1 的 `#0C3A46` /
  `#1EB5CD`，`docs/ICON.md` 记录 v1 设计与生成方式。

- **删除顶部工具栏行。** 第二行（◀▶、Graph/Text、Analyze、AI、主题、语言、项目路径、×）的每个
  入口都在别处：后退/前进入 **Jump** 菜单，Graph/Text 用空格或命令面板，分析重跑在
  **Options → Analyze functions**（运行期间同一位置显示“分析中… Ns”与「取消」，补回原先只存在于
  工具栏的进度/取消入口），主题 `Ctrl+T`，语言与 AI 在 Options/命令面板，项目路径在窗口标题。
  删掉后顶部只剩菜单栏 + 导航带，省约 30px；DEMO 走查同步改写。截图待重拍（现有
  `docs/images/` 仍是旧工具栏）。

- **Strings 视图改用 IDA 同款的 `Shift+F12`。** IDA 的 Strings 窗口就是 `Shift+F12`，ReCraft
  此前把 Strings 绑在 `F4`。现在 `Shift+F12` 打开/聚焦 Strings（页签关掉时重新停靠），Views
  菜单的工具提示同步为该组合；`F4` 不再响应（IDA 的 F4 属于调试器，ReCraft 没有对应命令）。
  新增无头测试：关掉 Strings 页签后按 `Shift+F12` 能重新停靠并置于前台。

- **最短字符串长度默认 4 → 5。** 与 IDA 8.3 的 *Minimal string length* 默认值一致（实测：把
  `strwinsetup_t.minlen` 设成 4 会多出 `.bss` 这类 4 字符串，设成 8 只剩 28 条；IDA 的 Length
  列含终止符，但最小长度不含）。该值现在是项目设置 `strings.min_len`，`analyze` 时读取、GUI
  的 `设置… → 重建` 时写回；代码里 `4` 的硬编码全部换成该设置或
  `DEFAULT_MIN_STRING_LEN`。notepad 的 golden 快照因此更新 17 份（同时包含上一条宽字面量修复），
  crackme/corpus/corpus86/go 与 `lint`、`metrics` 不变（notepad 仍是 494/506 结构化、覆盖 99.6%）。

- **`recraft-ai` 依赖 `recraft-analysis`。** 分析助手的工具与 `analyze` 共用同一份 API 与
  `/proc` 分类规则，不再复制一份；依赖方向仍单向（`recraft-analysis` 不反向依赖
  `recraft-ai`），构建依赖图无环。

- **加载层不再假设「PE 即全部格式」。** `recraft-format` 现在有格式中立的 `Image`、`Format`
  与 `Arch`，`Loader` trait 返回带格式与架构的 `LoadedImage`，`load()` 按魔术字分派；
  ELF64 与 ELF32 的加载器随后按同一接口接入（见上「ELF64（x86-64）支持」「ELF32（i386）
  支持」）。项目把 `format` 与新增的 `arch`
  写进 `meta`，镜像 JSON 的键从 `pe_meta` 改为 `image_meta`，旧项目仍从 `pe_meta` 读取，
  不需要重新导入。这是一次零输出变化的重构：789 个 golden 快照、`lint` 与反编译文本不变。

- **CI 增加 Linux 作业。** `core crates (Linux)` 在 `ubuntu-24.04` 上跑 11 个可移植 crate 的
  测试，用来持续证明 ADR-009 的可移植性；它也是 ELF 语料（只能在 Linux 上编译）的前置条件。

- **调用约定改为按架构查表。** `recover_l2` 不再用 `image().is_64` 二分，而是按
  `session.arch()` 查表：x86 仍靠尾声的 `ret imm16` 区分 cdecl/stdcall，x64 与 AArch64
  （AAPCS64）用无关键字约定。`recraft-core` 重导出 `Arch`/`Format`/`Image`/`LoadedImage`，
  反编译器因此不必直接依赖加载层。

- **lint/渲染改为只读快照 + 按函数并行。** 反编译渲染现在只依赖只读的 `SessionView`
  （`Session` 与新增的 `SessionSnapshot` 各实现一次；快照预读段字节、名字、原型、字符串
  元数据并实现 `Sync`），`recraft lint` 用 rayon 按函数并行。同时把 `DecodeCache` 命中时
  O(缓存大小) 的 LRU 扫描改成 O(1) 查找 + FIFO 淘汰。Go 3261 个函数的全量 L1 自检
  **19 分 39 秒 → 约 2.7 秒**，L1+L2 约 14 秒；notepad 54.8 s → 8.5 s、crackme 40.5 s →
  0.5 s；五套 lint 输出逐字节不变，789 份 golden 快照不变。

- **CI 动作升到 Node 24，Linux 作业固定镜像。** `actions/checkout` v4 → v7、
  `actions/upload-artifact` v4 → v7，消掉 GitHub Actions 报的 Node.js 20 弃用警告（这些动作从
  v5 起声明 `node24`，要求 runner ≥ 2.327.1，GitHub 托管 runner 已满足；v6/v7 的其余改动——
  凭据写独立文件、`pull_request_target` 禁止检出 fork——与本仓库无关）。`core` 与 `licenses`
  两个作业改用 `ubuntu-24.04`：`ubuntu-latest` 从 2026-10-19 起迁往 Ubuntu 26，而提交的
  `tests/golden/elf{,-cpp}` 依赖镜像里的 gcc/glibc，静默换镜像会让快照抖动；升级镜像要在
  同一个 PR 里用 `RECRAFT_REGEN_ELF_SNAPSHOTS=1` 重建快照。

- **演示脚本默认用 release 二进制。** `scripts/demo.ps1` 以前固定 `target/debug`，发布会
  后演示里的 MCP `serverInfo.version` 还是旧版本；现在优先 `target/release`，缺失才回退
  debug 并构建。

### 修复

- **旧工程打开时会刷新字符串列表。** 字符串的抽取规则带一个 `strings.rev` 版本号，写入工程
  元数据；打开工程时若版本不符就按当前规则重新抽取并保存。否则升级后旧工程里仍显示升级前
  抽出的文本——比如 banner 前多出的那个 `O`，反编译视图是对的、Strings 面板却是旧的。

- **可以拿 IDA 的字符串列表对拍了。** 新增 `scripts/ida-strings-dump.py`（`ida64.exe -A -S`
  调用，`idautils.Strings()` → JSON）与 `scripts/compare-ida-strings.ps1`（自动 import/analyze
  目标、跑 IDA、按地址比对并打印差异）。默认 IDA 路径是
  `D:\sec_tools\IDA_Pro_v8.3_Portable\ida64.exe`，可用 `-Ida` 覆盖。
  crackme 实测：616 个共有地址文本 **全部一致**；仅 ReCraft 多 8 条（PE 头里的
  `!This program cannot be run in DOS mode.`、各节名，以及修正后的 banner）；仅 IDA 多 468 条
  （都在代码段里，是 x86 操作码被当成可打印串，我们在扫描时跳过已解码代码）。

- `recraft strings --json` 不再 `trim()` 文本：`"Enter flag: "` 这种尾随空格与
  `"  Simple Crackme…"` 的前导空格现在与字节、与 IDA 一致（UI 原本就不裁剪）。

- **字符串从代码引用的位置开始，不再多带一个前导字节。** crackme 里的乱序表以 `O` 结尾，
  紧接着就是 `"=========================================="` 且中间没有 NUL，线性扫描于是一次把
  那段报成 43 个字符的 `O====…`。现在提取后会用数据引用把候选串“吸附”到真正被引用的地址
  （`0x1400183c0`，42 个 `=`，与 IDA 的 Strings 窗口一致）；前缀只有在自身长度达到阈值时才
  单独保留。

- **Strings 面板加了可见的“编辑字符串…”按钮。** 以前只能右键行 → 编辑，不容易发现；按钮在
  选中一行后可用（右键菜单仍在）。新增 i18n 键 `ui_edit_string_hint` 并补了
  `a_string_that_starts_mid_run_begins_at_its_reference` 回归测试（用仓库里的 crackme 语料，
  断言 banner 恰好 42 个 `=` 且没有 `O====` 候选）。

- **“打开”对话框也能直接选二进制了。** 以前 `File → Open` 只列 `.rcraft`，ELF/PE 只能走
  `Import` 或拖进窗口；很多人会先点 Open，看不到 `tiny.elf` 就以为导入失败。现在对话框同时
  提供工程、可执行文件与全部文件三个过滤器——`open_path` 本来就会按扩展名分派，选中的二进制
  会走导入流程。新增回归测试 `the_aarch64_elf_fixture_imports_from_the_open_path`：把
  `tests/fixtures/aarch64/tiny.elf` 拷到临时目录后调用 `open_path`，断言不报错且拿到工程。

- **栈槽按 rbp 深度命名（IDA 风格）。** `[rbp-0x18]` 现在叫 `var_18`、`[rbp-8]` 叫
  `var_8`，与 IDA 一致。此前打印器在 `stack_layout` 证明不了帧时（prologue 里有 `pop`、有
  碰 rsp 的 intrinsic 等）会退化成 rsp 相对命名，同一函数里两个槽的名字正好反过来。
  做法：从 `push rbp; mov rbp, rsp; sub rsp, N` 读出帧大小（`sub rsp, 0x20` 的立即数种类
  是 `Immediate8to64`），结构化结束后把 `var_<rsp 偏移>` 重命名成 `var_<帧深度>`；两阶段
  替换避免 `var_8 ↔ var_18` 互相吃掉，只改帧内槽。crackme 的 `verify` 现在是
  `var_18 = rdi;`（参数槽）+ `var_8 = 0;`（计数器）；160 张快照里 5 张按新命名更新，
  diff 只有槽名；结构化率与测试全绿。

- **单次拷贝的参数直接内联，段前缀读取与栈守卫也不再是 `__asm`。**
  - 拷贝传播：`v1 = arg1; v2 = strlen(v1);` 这种“只有一个定义、只使用一次”的参数拷贝
    内联到使用点，声明与赋值一起消失（crackme 的 `verify` 现在直接 `strlen(arg1)`）；
  - `fs:[disp]` / `gs:[disp]` 的 8 字节读取在 `read_operand` 里识别为
    `__readfsqword` / `__readgsqword`，`sub rdx, fs:[0x28]` 因此是真实的减法而不是
    `__asm`，后续条件也能建模；
  - 新增 `hide_stack_guard_typed`：识别 GCC 内联的 canary 检查
    （`vX = __readfsqword(0x28)` + `reg -= __readfsqword(0x28)` + `if (…) { __stack_chk_fail(); }`）
    并整体删除，函数尾声恢复成干净的 `return 1;`。
  实测（ctf-simple-crackme）：intrinsic 指令 4 → 2（覆盖率 98.2% → 99.1%），inline asm
  13 → 11；crackme-real 93.3%、notepad 97.8% 的结构化率不变。

- **循环内“早退到函数尾声”的分支不再被丢弃。** 有些函数的循环体里有一条失败路径直接跳到
  函数尾声（`mov eax, 0; jmp <epilogue>`）。结构化器把这种条件分支的汇合点算成尾声块后，
  另一条臂落在 stop 集里、既不是 break/continue 也不是 loop-exit，于是被静默丢掉——按输出
  会死循环而不是返回失败值（`ctf-simple-crackme` 的 `verify` 就是这样）。新增
  `escape_to_return()` / `emit_escape_chain()`：这类短链离开当前区域且终点是返回块时，发成
  `else { …; return; }`（两条臂的极性分别处理）。真实 crackme 语料的结构化率 93.1% → 93.3%，
  notepad 保持 97.8%，`lint` 0 findings；`crackme` golden 更新 2 张。

- **AArch64 解码器从 yaxpeax-arm 换成 capstone。** 理由是可维护性：yaxpeax-arm 只有 51 个
  GitHub star、单一维护者，而 capstone 有 9,187 star、被主流逆向工具长期使用。落地：移除
  `yaxpeax-arm`/`yaxpeax-arch`，改用 `capstone = "=0.13.0"`（`full` feature，C 构建由
  `capstone-sys` 完成），A64 适配层重写为 capstone operand detail → `DecodedInsn`，handle
  按线程复用；capstone 的别名寄存器（`lr`/`fp`/`ip0`/`ip1`）在适配层规范化回 `x30`/`x29`/
  `x16`/`x17`；capstone 拒绝解码的 `udf #imm` 按编码补回。x86 仍是 iced，lifter 与反编译器
  零改动。验证：与 `go tool objdump` 对拍仍是 **100/100 函数逐指令一致**，覆盖率仍是
  **96.3%**（2223/2308），32 份 A64 golden 与全部测试不变。代价：C 工具链构建、静态链接
  体积与 unsafe FFI 面（隔离在 capstone crate 内，本仓库仍 `forbid(unsafe_code)`）。

- **代码签名废弃（2026-11-14，用户决定）。** 不再申请 SignPath Foundation、Certum 开源证书
  或 Azure Trusted Signing，也不购买 OV/EV 证书；发布物保持未签名，`SHA256SUMS.txt` 是
  完整性凭据，README 保留 SmartScreen 操作说明。`docs/SIGNING.md` 改为废弃记录（含当初的
  成本/资格调研与重启方法），`docs/RELEASE.md` 的签名章节同步；`.github/workflows/release.yml`
  保留打包/校验/可选发布能力，只移除 SignPath 占位。

- **AArch64 操作数三处修正（由 capstone 对照实验发现）。** 一是栈指针被拼成 `xsp`/`wsp`，
  正确是 `sp`/`wsp`；二是 SIMD 寄存器只输出一个裸 `v`，现在保留编号、元素宽度与车道
  （`v3`、`v3.4s`、`v3.s[1]`、`{v2.2d, v3.2d, v4.2d}`）；三是 `movk`/`movz`/`movn` 的 16 位
  lane 与 `lsl #0/16/32/48` 被折叠，lifter 把每一段都当作 `<< 16`，Go 二进制里常见的 64 位
  常量重建因此全错——现在按编码字恢复 `imm16` 与 `hw*16`，伪 C 输出
  `x6 = ((x6 | (0x38e3 << 0x20)) | (0xe38e << 0x30))`。新增三条回归测试
  （`a_movk_keeps_its_lane_and_shift`、`the_stack_pointer_is_spelled_sp` 等）。

- **AArch64 上 `--l1`/`--l2` 回退到 L0，而不是报错。** 块结构化器仍只吃 iced 指令，
  `pseudocode_l1`/`pseudocode_l2` 在 AArch64 上会走到 `insn_at` 拿到空指令并报
  `internal error: no basic blocks`。现在两者在 AArch64 上直接回退到 A64 L0 渲染器
  （线性 + 标签），命令行不再失败；新增回归测试 `aarch64_l2_falls_back_to_l0`。
  同时把 ROADMAP 里「承诺 L2」的口径改为如实描述：ARM64 的范围是反汇编 + 函数/调用图 +
  字符串 + L0 伪 C，结构化 L2 需要中立 CFG，列为后续项。

- **`__asm` 收敛：系统指令与内存填充改用带类型的名字。** IR 新增
  `Stmt::PseudoCall`（名字 + 带类型实参）与 `Expr::Builtin`（`__rdtsc`、`__readgsqword`），
  lifter 现在把 `int 0x29` 渲染成 `__fastfail(ecx)`、`prefetch*` 渲染成
  `prefetch*(&x)`、`rep stosb` 渲染成 `memset(dst, byte, count)` 并写回 `rdi += rcx;
  rcx = 0;`、`rdtsc` 渲染成 `rax = __rdtsc(); rdx = rax >> 32;`、`mov r64, gs:[disp]`
  渲染成 `__readgsqword(disp)`。notepad 的 `__asm` **104 → 84**（intrinsic 覆盖率
  99.6% → 99.7%），lint 两套 0 findings，golden 只改 4 张（都是同一类替换，语义等价）。
  双输出的 `div`/`mul` 与原子 `xchg` 未动：它们需要 IR 临时量，32 位 `div` 的尝试已作为
  负结果记录在待办里。

- **共享尾声不再让冷路径跨着 `return` 跳回去。** 有些函数的冷路径算完结果后跳回函数中段
  的共享尾声（`xor eax,eax` + 收尾 + `ret`），旧输出会在主路径的 `return;` 之后再写一段
  `goto loc_…`。发射层新增 `copy_return_tail`：向后的无条件/条件跳转若指向已发射的短尾声
  （≤4 块、≤16 条语句、纯直线链、无跳转表、非循环头、以 `return` 结束），就把尾声复制到
  跳转点并去掉 `goto`。crackme 结构化 460→**461（93.1%）**、回退 35→**34**、标签
  196→**191**；notepad 标签 258→257。两套 lint 0 findings，golden 仅 1 张按新输出更新
  （语义等价，分支极性随复制对调）。

- **循环出口的守卫跳转改写成 `break`。** `fold_backward_gotos_into_loops` 折叠出的
  `do { … } while (…);` 后面紧跟 `loc_X:` 时，循环体内跳向该标签的 `if (c) goto loc_X;`
  现在写成 `if (c) break;`（有嵌套循环则拒绝，避免 `break` 绑到内层）。notepad 结构化
  **494 → 495（97.8%）**、回退 **12 → 11**、标签 258 → **254**：其中 `sub_140012f38`
  从 3 处 goto 降到 **0**，不再计入回退；crackme 标签 196 → **187**。这是「多入口循环」
  时间盒的第二步，剩余形状（公共失败处理器、前向跨区域 join、未建模标志跳）仍待区域模型。

- **ELF（gcc）反编译的两个编译器簿记问题。** 一是字符串字面量：GCC 把一个地址存在寄存器里复用，
  L2 曾输出 `v5 = "===="; v6 = v5; puts(v6);`，现在只被赋值为字面量的局部量会在使用点展开并删掉
  声明（`strpbrk(&var_0, "\r\n")`、`__printf_chk(2, "Enter flag: ")`）；`&vN`、二次赋值或 `vN++`
  时仍保留变量。二是栈保护：`mov rax, fs:[0x28]` / `var_108 = rax` 与每个出口的三行检查属于编译器
  簿记，当该槽只被这套 idiom 使用时整组隐藏，`return 0;` 不再被遮住、也不再出现 `return eax;`。
  crackme.elf 的 `main` 因此从“字面量装进变量 + `return eax`”变成可读的调用点；剩余 5 处 `goto`
  是 `docs/NEXT.md` §1 的多入口循环缺口，已有回归测试钉住这两项。

- **ELF 调用第 5、6 个寄存器实参不再让整次导出 panic。** SysV 的整数实参寄存器有六个
  （`rdi/rsi/rdx/rcx/r8/r9`），但记录「实参寄存器最近写入值」的 `arg_values` 只有四个槽
  （`arg_slot()` 也只认前四个）。直接调用带五个以上实参、且第五个正好是 `r8` 时，
  `call_argument()` 用 `slot` 索引该数组越界 panic，`recraft-cli decbench` 因此在中途
  （写出 64 个 `.c` 后）中止。读路径改为 `.get(slot)`，缺失时退回按表达式渲染寄存器名，
  与未被跟踪的槽行为一致。顺带把「不支持的 ELF 机器」报错写清楚：`EM_ARM`（0x28）现在
  明确提示需要 ARM32 lifter，不再误写成「arm64 with the ARM64 lifter」。

- **GUI 的「导入」也能选 ELF 了。** 文件对话框此前只挂 PE 扩展名（`exe`/`dll`/`sys`），而 ELF
  样本多半没有扩展名（`a.out`、`busybox`），在过滤后的对话框里根本不显示，看起来就像「只能导入
  PE」；导入本身与格式无关（`Session::create` 按魔术字分派，拖放和 CLI 早就能导入 ELF）。现在
  对话框列出 `elf`/`so`/`bin`/`out` 并增加「所有文件」兜底（rfd 只在没有任何过滤项时才自动加
  `*.*`），菜单和命令面板的文案由「导入 PE…」改为「导入可执行文件…」，拖放遮罩与空视图提示同步
  改成 PE/ELF。新增两个 UI 测试：无扩展名的 ELF 导入后 `format == Elf` 且自动开始分析；导入
  过滤表里同时保留 PE 与 ELF 扩展名。

- **反汇编列标题与各列对齐，字形也不再被顶部裁掉。** 列标题改成常驻后还留着两处毛病。一是整行
  标题用 `{:<14}` 按字符补空格，而中文列名比一个等宽字符宽，`助记符`/`操作数` 就比它们下面的
  列整体右移；现在每个列名按列起点（第 0/14/60/69/105 个等宽格，与行里的 `{:width$}` 字段一致）
  单独绘制。二是标题按 15 px 行高居中、又裁剪在那条 15 px 的带子里，中文字形框比带子高，顶部
  被削掉约 1 px；现在带子高度按实际行高撑开（`max(row_height, 行高 + 2)`），且只做水平裁剪，
  字形上下都完整，标题与第一行之间也不会叠字。

- **反汇编视图的列标题不再随滚动消失。** 列标题（地址/字节/助记符/操作数/注释）原来画在滚动区
  内容里，是列表的第 0 行，滑轮一滚就跟着指令一起滚出顶部——只有回到最顶才能再看到。现在它和
  字符串窗口、交叉引用对话框一样固定在列表上方：竖向滚动不动它，横向滚动时按偏移跟随内容。

- **字符串视图里带换行的字面量不再挤坏相邻行。** PE 的 DOS stub（
  `This program cannot be run in DOS mode.\r\r\n$`）这类含控制字符的字面量此前被 egui 按 `\n`
  折成两行、以行中心垂直居中，于是第一行压到上面的列标题、第二行压到下一行，两行又都被行矩形
  裁掉，看上去就是「字符串只显示了一半」。字符串窗口现在按 IDA 的一行一条渲染：控制字符转义成
  可见文本（`\n`/`\r`/`\t`/`\xNN`），行内不再出现换行，Ctrl+C 复制的整行也保持单行。
  同时按 IDA 的做法把「字符串」列宽按最宽的一条字面量撑开，内容超出窗口时整行（含列标题）
  可以横向滚动，长字符串不会再被静默截断在窗格右边缘。

- **输出窗口的日志行不再相贴。** 输出窗口原来固定 11 px 等宽字、行距只有 3 px，一行字的下缘
  正好压在下一行的上缘上；中文行最上面一两行笔画本来就淡，贴着上一行看过去就像「顶部被挡住」。
  现在输出窗口用与列表一致的等宽字号，逐行按 galley 尺寸排布并留出真实行距，列表顶部也加了
  内边距：行与行、首行与标签栏都分得开。（顺带核查过：等宽字族的中文回退字形本身完整，用平顶
  字形「口」实测顶横都在，`MONO_CJK_Y_OFFSET_FACTOR` 的基线补正不需要改。）

- **输出窗口的日志可以选中复制了，行为与 IDA 的 Output 窗口一致。** 上面那次「逐行按 galley
  排布」把日志行从可选择的标签换成了直接绘制的 galley，鼠标能滚不能选，Ctrl+C 也没有内容可拷。
  现在输出窗口有一套与反汇编/反编译视图相同的手动文本选择：按下锚定、拖动跨行选中（拖出窗口上下
  边缘会继续选到首/末行）、双击选词、Shift+点击扩选；**Ctrl+A 选中整个输出窗口**（不是光标所在
  的一行），Ctrl+C 按行复制选中文本并像其他窗格一样在状态栏报告行数；右键菜单提供「复制」与
  「全选」。选中高亮按 galley 的行分段绘制，长日志行折行后每一段都正确高亮；中文与 `error:`
  红字配色、行距、自动滚到底部都不变。日志超过 500 行触发裁剪时选择会被清空，避免高亮错位。
  复制后的状态提示按实际选择报告：整行选择是「已复制 N 行」，只选了一行的一部分（或双击选中的
  一个词）则报「已复制 M 个字符」，不会再把片段说成「已复制 1 行」。

- **宽字符串字面量不再丢掉首字符。** 反编译器的字面量兜底只认窄串：不在字符串表里的短宽字面量
  会被读成 `"S"`、`"%"`、`"E"`（notepad 的 `RegSetKeyValueW(..., "Software\\Microsoft\\Notepad", …)`
  此前显示成 `"S"`）。`read_c_literal` 现在先识别 UTF-16LE（高字节为 NUL、双字节 NUL 结尾），
  再退回窄串；notepad 的 17 份 golden 快照随之更新，恢复出 `Software\\Microsoft\\Notepad`、
  `Windows.Foundation.Uri`、`%d`、`"\r\n"`、`"*.*"` 等完整字面量。

- **ELF 的 API 标签现在落在调用点上。** 普通 ELF 通过 PLT 桩（`jmp [rip+got]`）调用导入
  函数，而桩本身不在函数列表里，所以此前只有少数 `-fno-plt` 风格的直接 GOT 引用能产生
  标签，真实 ELF 样本的 triage 几乎是空的。`analyze` 现在扫描可执行段里的 `ff 25` 桩
  （含 CET 的 `endbr64`/`bnd` 前缀），把 `call <桩>` 解析成导入名并在调用点打标签：样本上的
  API 标签从个位数升到数千，`suspicious` 能正确归到 `main` 等具体函数；PE 的 IAT 路径不受
  影响，L2 输出不变。

- **`Reg` 前缀不再把无关符号判成注册表。** 旧规则是 `contains("REG")`，ELF 的
  `_ITM_deregisterTMCloneTable`、`__register_frame_info` 都被标成 registry，`RegisterClassW`
  也永远到不了 ui 规则；现在按 `RegOpen`/`RegSet`/`RegQuery`/`RegClose` 这类动词匹配，
  ELF 样本上的假 registry 标签归零，真正的 `Reg*` API 不受影响。

- **冷片段合并只对 PE 生效。** `merge_pdata_functions` 是 `.pdata` 的概念（把落到下一段里的
  冷片段接回原函数）；ELF 的范围来自 `.symtab`/`.eh_frame`，本来就精确，`analyze` 现在对
  非 PE 格式直接按原样使用，不再套用 PE 的合并启发式。

- **重叠段不再撞 UNIQUE 约束。** 真实 ELF 里 `.tbss` 与 `.bss` 同址（PE 也可能重叠），
  `Segments::from_image` 现在按地址排序后丢弃落在前一段内部的段（相邻段保留），修复了
  `UNIQUE constraint failed: segment.start` 导致整个二进制打不开的问题；DecBench 套件里
  另有 5 个 ELF64 因此从跳过变可用。

- **`recraft-cli … | head` 不再 panic。** Rust 默认忽略 `SIGPIPE`，管道被消费方提前关闭时
  `println!` 会以 broken pipe 失败并 panic（退出码 101）。现在 Unix 恢复 `SIGPIPE` 的默认
  行为（安静退出，状态 141），Windows 把 `os error 109/232` 的 stdout 写失败转成安静退出
  （状态 0）。CI 的 Linux 作业加了对应的回归检查。

- **`endbr64`/`endbr32` 不再算未建模指令。** Ubuntu 的 gcc 默认开 `-fcf-protection`，在
  每个函数入口插一条 CET 落点；提升器此前把它当 `__asm`，于是第一版 Linux 语料的
  覆盖率只有 **84.8%**（43 个函数几乎每个一条）。现在与 `nop` 一样只产生 fallthrough，
  并补了单元测试。

### 界面

- **主题令牌与现代化外观。** `docs/UI.md` 定下设计基线（三层近黑表面 surface_0/1/2、
  1px 发丝边框、单一青色强调 `#40CDE0`、间距 4/8/12/16、圆角 6/10/12、交互态与可访问性
  要求）；`Palette` 扩展 surface/border/muted/accent（暗/亮各一套），`apply_theme` 把它们
  写进 egui Visuals（三层表面、控件 6 / 菜单 10 / 窗口 12 圆角、强调色选择态、超链接与
  焦点统一、仅弹层有柔和阴影）。欢迎页改为 24px 大标题 + 青色主操作 + 最近项目卡片；
  顶栏与状态栏改为带发丝边框的 surface_1 条；标签页并入表面阶梯；次级文字统一用 muted。
  渲染回归由 `the_modern_theme_lands_the_documented_tokens` 钉住，可访问性由
  `the_palette_meets_the_documented_contrast_floor`（正文/次级 ≥4.5:1、强调色 ≥3:1）守住。

## [0.1.0] - 2026-11-08

首个公开技术预览：Windows PE 静态分析 + 自研反编译器 + IDA 风格原生界面 + 内置 MCP
服务器 + AI 辅助。

### 摘要

- **分析**：PE32/PE32+（x64 + Win32），函数发现、字符串、四类交叉引用、API 行为标签、
  Go/Rust/C++ 运行时符号恢复。
- **反编译**：自研 LIR → SSA-lite → 结构化伪 C；L2 带签名、ABI 参数、局部变量、结构体
  字段与数组下标。输出的每个 token 都能映射回指令地址。
- **质量门禁**（全部可复现）：corpus 结构化 100% / 语义覆盖 97.4–97.6%；notepad
  结构化 **494/506（97.6%）** / 覆盖 99.6%；crackme 460/495（92.9%）；Go 2998/3261
  （91.9%）；**789** 份 golden 快照 + 六条输出不变量。
- **界面**：egui 原生 IDA 风格工作区，中英双语，布局/主题/缩放持久化。
- **命令总线**：每次编辑（重命名/注释/原型/类型）都记入日志，可撤销，可批量原子应用。
- **MCP**：stdio 与 HTTP 两种传输，只读工具 + `--write` 写工具，分页、结构化结果、
  资源与 prompt 模板。
- **AI**：解释、命名、摘要、自然语言查询、伪代码润色，以及项目级 agent；**只建议，
  不静默写入**。
- **CLI**：全部功能可用并带 `--json`。
- **发布**：便携 zip + WiX v5 MSI + SHA256SUMS，配套校验脚本与 CI。

### 新增

**分析与格式**

- PE32/PE32+ 加载：节、导入、导出、TLS 回调、`.pdata` 展开信息；畸形输入不 panic
  （确定性畸形回归 1 300 例）。
- 函数发现：入口、导出、TLS、`.pdata`、调用目标、跳转表、Go `pclntab`、扫描兜底。
  间接调用不再截断函数扫描，notepad 由此从 502 增到 **506** 个函数。
- 字符串与交叉引用：code/data/import/offset 四类，字符串按 ASCII 与 UTF-16LE 解码。
- API 行为分类（网络、持久化、注入、回调、反分析）与 `ai triage` 初筛。
- 增量重分析 `reanalyze --addr A --len N`：只重算区间内函数，区间外逐字节不变。

**反编译**

- L0 平铺 / L1 结构 / L2 类型三层；L2 恢复签名、参数（x64 四个寄存器 + 栈参数）、
  局部变量、结构体字段与 `byte_140018380[i]` 形式的数组访问。
- 局部变量重建：notepad 含寄存器名的行从 21 037 降到 **146**（严格口径，−99.3%），
  477/502 个函数体内不再出现机器寄存器名（`__asm` 除外）。
- 控制流恢复：`if`/`else if`/`while`/`do-while`/`switch` 重建、共享尾块复制、循环双出口
  节点分裂、后支配 join、常量与地址折叠。
- CRT 命名：内置 8 条静态 CRT 签名（`printf`/`puts`/`fgets`/`fflush`/`strpbrk`/`strcmp`/
  `strlen`/`__acrt_iob_func`）、`signature-export`/`signature-import`（函数头字节模式，
  地址字节通配）、启动代码识别（`main`/`WinMain`/`DllMain`）。
- 内联汇编大幅收敛：`bsf`/`bsr`/`popcnt` → `ctz`/`clz`/`popcnt`，`cdq`/`cqo`/`cwd`、
  `imul`、`lock xadd`、`sbb`、`bts`/`btr`/`btc`、`cmpxchg` 等提升为 C；notepad
  `__asm` 138 → **104** 处。
- L2 非法 C 清零：`while … else`、循环外 `break`/`continue`、`return __asm` 均为 0。

**界面**

- IDA 风格工作区：菜单栏、工具栏、导航带、Functions、图概览、Output、状态栏；
  统一深色调色板（面板 `#1e1e1e`、视图 `#141414`）与 Consolas/Segoe UI/微软雅黑字体。
- 文档标签：反汇编、反编译、十六进制、字符串、局部类型、导入、导出、AI；Names、Xrefs、
  Segments 默认隐藏但可从 Views 打开。
- 视图操作：`Space` 图/文本切换、`Tab` 在反汇编与伪 C 之间往返、`F5` 反编译、
  `X` 交叉引用对话框、`Ctrl+P` 命令面板、`Ctrl+W` 关闭项目、`Ctrl+=`/`-`/`0` 缩放。
- 语法着色：反汇编的助记符/操作数/寄存器/字面量/字符串分色，伪 C 与 AI 润色结果同样着色。
- 图视图：分层 CFG 布局、按边种类着色、Fit/缩放、可点击的概览迷你地图。
- 字符串视图：IDA 式 Address/Length/Type/String 四列、斑马行、跟随光标；字符串窗口滚动
  按地址空间行走（指令、`db` 字面量、原始 `db` 三种行）。
- 十六进制视图按 IDA 转储布局（16 位地址、紧凑大写字节、ASCII 尾部）。
- Fluent 本地化（`en-US.ftl` / `zh-CN.ftl`，148 条消息），语言写入 `layout.json`。
- 拖放打开 PE 或 `.rcraft`、最近项目、欢迎页在无项目时始终在前台。
- 中英混排基线对齐修复，底部状态栏统一等宽。

**存储与命令总线**

- SQLite + WAL；用户数据与派生数据分离，派生数据可随时重建。
- 日志化命令总线：所有写入带 `origin`（`gui`/`cli`/`mcp`/`ai`/`user`）与 `batch`，
  `undo` 还原最近一条或整个批次并报告还原内容。
- 伪代码缓存：按"可能改变输出的全部输入"取指纹，shell32 上 14 768 行的函数重复读取
  从 9.8 s 降到 **16 ms**。

**MCP**

- stdio 与 streamable-HTTP 两种传输：bearer token（常数时间比较）、非回环 `Origin` 拒绝
  （DNS 重绑定防护）、每个连接独立 `Session`，慢反编译不再阻塞其他请求。
- 只读工具：`list_functions`、`list_strings`、`xrefs_to`、`xrefs_from`、`callgraph`、
  `search_bytes`、`list_exports`、`get_metadata`、`get_pseudocode`、`function_summary`、
  `find_api_callers` 等；全部支持 `offset` 分页并报告 `next_offset`。
- `serve-mcp --write`：`rename`、`set_comment`、`set_prototype`、`apply_type`、
  `define_function`、`undo`、`batch`；每次写入走 GUI 同一条命令总线，可撤销。
- 工具带 `title`/`annotations`/`outputSchema`，结果附 `structuredContent`；提供
  `triage_sample`、`explain_function`、`propose_names`、`ctf_outline` prompt 模板与
  资源订阅通知；协商 `2024-11-05` / `2025-06-18` 协议版本。

**AI**

- 函数解释、重命名建议、样本摘要、自然语言查询、伪代码润色；结果流式输出并显示思考过程
  （可折叠）。
- 项目级 agent（`ai ask`）：在 13 个只读工具上多轮取证，回答跨函数问题，工具轨迹可展开。
- provider：内置 DeepSeek、OpenCode Go，支持任意 OpenAI 兼容端点与本地 HTTP；密钥用
  Windows DPAPI 按当前用户密封保存。
- prompt 脱敏、结果缓存、调用审计、token 预算与 `ai eval-names` 命名基准（含人工别名集）。
- 写入永远是建议：重命名/原型经用户确认后走命令总线。

**命令行**

- `import`、`analyze`、`disasm`、`decompile`、`strings`、`imports`、`funcs`、`xrefs`、
  `cfg`、`search`、`callgraph`、`metrics`、`lint`、`golden`、`export-pseudo`、
  `signature-export`/`-import`、`serve-mcp`、`ai`、`batch`、`reanalyze`，全部支持 `--json`。
- `golden` 快照 + `lint` 六条输出不变量（goto 有标签、标签唯一、括号平衡、无条件空、
  签名声明的 `argN` 齐全、`loc_` 不在签名之上），作为改动护栏。

**打包与合规**

- 便携 zip（含整棵 `docs/`）与 WiX v5 MSI：按机器安装到 `%ProgramFiles%\ReCraft`、
  `.rcraft` 关联、App Paths、开始菜单、VC++ 运行库启动检查。
- `SHA256SUMS.txt`、`verify-package.ps1`（哈希/条目/包内二进制全链路）、
  `verify-msi.ps1`（结构/载荷/安装→CLI→卸载）。
- CI：fmt/clippy/test、corpus 质量门禁、e2e、1 GiB 性能门禁、文档链接检查、zip 与 MSI
  两个打包作业。
- 许可为 **AGPL-3.0-only**（ADR-013，移除商业许可与 CLA），贡献走 DCO；SPDX 头检查、
  `cargo-deny` 许可证/禁用/来源策略、`NOTICE.md` 组件清单。

### 修复

- **反编译器语义错误**（均带回归测试与 golden）：循环双出口丢弃"搜索耗尽"边；残留基本
  块落空进无关代码；共享尾块复制改写条件跳转；常量折叠越过定义支配；条件跳转的
  fallthrough 被假定为下一条基本块（crackme `main` 曾在循环耗尽路径打印 "Correct!"）；
  `while (1)` 循环体落空时缺 `break`。
- **界面**：无项目时反汇编标签（欢迎页）被 `layout.json` 恢复的标签盖住；AI 面板内容被
  裁到面板下方而"点了没反应"；中英混排基线错位 3 px；数据视图向上滚动时字符串变成
  反汇编垃圾。
- **MCP**：`filter` 在 `limit` 之后执行导致匹配被静默丢弃；`get_pseudocode` 单次返回
  1.5 MB 撑爆客户端；HTTP 令牌比较可被时间侧信道。
- **AI**：DeepSeek 预置模型 id 已退役；润色在官方端点等约一分钟才出首个 token；
  OpenCode Go 推理模型润色超时。

### 变更

- NSIS 安装器整体移除，改为 WiX v5 MSI（单一安装器 + 便携 zip 覆盖免安装场景）。
- AI 改为纯侧栏助手（无 AI 停靠标签），移除离线/启发式 provider：未配置 LLM 时明确拒绝
  运行，而不是回退到规则式结果。
- 默认文档标签顺序调整为 反汇编、反编译、十六进制、字符串、局部类型、导入、导出、AI。
- 主视图更名：合并视图 → **反汇编**，伪代码窗格 → **反编译**。

### 已知限制

- **多入口循环**（不可规约流图）仍需 CFG 级重写：notepad 有 12 个函数保留 `loc_`/`goto`
  （其中 `sub_140013154` 一个占 371 处），Go 的 263 个回退几乎都在 runtime 内部。
  IDA 在这些形状上同样输出 `goto`。
- 仍有内联汇编：notepad 104 处，集中在原子指令、间接 `jmp` 与未建模标志的分支。
- 只做静态分析：**没有调试器**、断点或动态跟踪（M5 规划中）。
- 只支持 Windows PE：**没有 ELF / ARM64**，也没有 IDA 插件、IDAPython 或 `.idb` 兼容。
- **不保证伪代码可编译**：可读性与地址映射优先，需要补 `extern` 声明与类型。
- 未做代码签名：SmartScreen 会提示"未知发布者"，请用 `SHA256SUMS.txt` 校验。
- AI 需要自备 provider（HTTPS 或本地 HTTP），仓库不携带任何模型或密钥。

### 验证

发布前在本机与 CI 上重跑（2026-11-08，Windows 10 x64 / MSVC 19.4x）：

- `cargo fmt --check`、`cargo clippy --workspace --all-targets -D warnings`、
  `cargo test --workspace`：全绿。
- `recraft-cli lint`：notepad 506 函数 / 1 012 段文本、crackme 495 / 990 段，
  **0 findings**。
- `recraft-cli golden --check`：**789/789** 通过（notepad 506、crackme 160、corpus 31、
  corpus86 32、Go 60），0 mismatch。
- `recraft-cli metrics`：corpus x64 31/31 结构化、覆盖 97.4%；x86 32/32、97.6%。
- `scripts/package.ps1` + `verify-package.ps1` + `verify-msi.ps1`：zip、MSI、哈希与
  包内二进制全链路通过。

[0.5.0]: https://github.com/qux-bbb/ReCraft/releases/tag/v0.5.0
[0.4.0]: https://github.com/qux-bbb/ReCraft/releases/tag/v0.4.0
[0.3.0]: https://github.com/qux-bbb/ReCraft/releases/tag/v0.3.0
[0.2.0]: https://github.com/qux-bbb/ReCraft/releases/tag/v0.2.0
[0.1.0]: https://github.com/qux-bbb/ReCraft/releases/tag/v0.1.0
