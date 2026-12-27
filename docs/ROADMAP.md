# 路线图（DESIGN §14 摘要）

> 状态更新于 2026-12-27：M0–M4 的功能、产物与安装器验证完成，**0.5.0（技术预览）已发布**
> （zip 23.9 MiB + Inno Setup `setup.exe` 19.3 MiB + `SHA256SUMS.txt`，在 GitHub Releases）。
> 从 0.4.0 起 Windows 安装包为 zip + setup.exe；0.3.0 及更早是 WiX MSI，升级前先卸载旧 MSI。
> 代码签名已于 2026-11-14 废弃；安装/卸载由 `verify-setup.ps1` 与 CI installer job 复验。
> 详细设计见 [DESIGN.md](DESIGN.md)，里程碑验收记录见 [M4.md](M4.md)。

| 里程碑 | 内容 | 状态 |
|---|---|---|
| M0 | 工作区/存储/PE 导入/反汇编基线、评测脚手架 | ✅ 完成 |
| M1 | 函数发现 + 字符串/xref/API 标签、CLI/UI 基线、undo/redo | ✅ 完成 |
| M2 | IR/lifter 语义覆盖、L1 结构化、L2 签名/ABI/类型、MCP 只读工具 | ✅ 完成（M2 验收时：corpus 覆盖 97.4%、结构化 100%；notepad 覆盖 99.4%、结构化 86.1%） |
| M3 | 质量门禁/golden、AI（解释/命名/摘要/UI propose-apply/http(s) provider/prompt 评测/缓存审计）、1 GiB 性能门禁、打包 | ✅ 完成 |
| M4 | 覆盖率冲刺、安装包验证、文档/演示、公开技术预览 | ✅ 完成并已发布至 **0.5.0**（2026-12-27，zip + setup.exe + SHA256SUMS 在 GitHub Releases，CI 复验安装/卸载）；代码签名已废弃（2026-11-14） |
| M5+（预览后） | 动态调试、插件/脚本 API、团队协作 | 规划中 |

## DESIGN 差距清单（v0.1 预览前）

已达成（可验证）：

- 反编译质量门禁：corpus 覆盖率 97.4% / 结构化 100%，2026-12-22 实测 notepad 覆盖率
  99.7% / 结构化 **98.5%（510/518）**，crackme **94.2%（488/518）/ 98.6% 覆盖率**；
  阈值 95% / 70%，CLI golden 八套 **935** 份快照（notepad 全部 518 个函数）全部通过；
  aarch64 的 32 份原始 L0 快照由 cargo 测试直接比对。更新细节见
  [REPORT-2026-12-21-decompile-quality.md](REPORT-2026-12-21-decompile-quality.md)。
- 调用参数与类型：x64/x86 实参、栈参数恢复、原型覆盖与指针 cast、间接调用/IAT 尾调用。
- AI（DESIGN §9.2 全部条目）：函数解释、命名建议、样本摘要、**自然语言查询**、**伪代码
  润色**（LLM 建议、不写回），provider 抽象/缓存/审计/prompt 评测齐备；命名准确率基准
  `ai eval-names`（`corpus/naming` 基准二进制，盲化候选符号）给出可回归的数字；**项目级
  Agent**（`ai ask`，13 个只读工具 + 工具轨迹）回答需要跨函数取证的问题。
- MCP：stdio + HTTP（bearer token），只读工具/资源，单测 + E2E 真实服务断言。
- CLI：import/analyze/disasm/decompile/strings/imports/funcs/xrefs/cfg/search/callgraph/
  metrics/golden/batch/serve-mcp/ai 全部可用并带 `--json`。
- 发布：绿色 zip（0.5.0 为 23.9 MiB）+ Inno Setup `setup.exe`（19.3 MiB）+ SHA256SUMS，
  `verify-package.ps1` 自动校验，`demo.ps1` 在 release 产物上 PASS，包内 exe 复现源码指标。

仍存在的外部/已知差距（不阻塞代码完成）：

1. **安装器**：Inno Setup 6 的 `setup.exe`（`packaging/inno/recraft.iss`）已生成，结构与载荷由
   `scripts/verify-setup.ps1` 校验（静态断言 + 三种静默安装的逐字节比对与卸载清理）；安装→CLI→
   卸载流程需提权提示符或 CI installer job，发布前在干净 Win10/Win11 各复验一次（按机器安装，
   需要一次管理员权限）。0.3.0 及更早发布的是 WiX MSI，升级前先卸载旧 MSI。
2. **代码签名**：**已废弃（2026-11-14，用户决定）**——不申请 SignPath Foundation、Certum
   开源证书或 Azure Trusted Signing，也不购买 OV/EV 证书。发布物保持未签名，
   `SHA256SUMS.txt` 是完整性凭据；归档见 [SIGNING.md](SIGNING.md)。
3. **UI 渲染快照 / README 截图**：gpui 无头交互测试已覆盖主要操作；README/DEMO 截图仍是
   2026-11-07 那一轮刷新（egui 版），GPUI 版实机图待补齐，动图尚未生成。
4. **增强项（非 v1 门槛）**：真正 SSA/phi、共享外键/嵌套结构体布局、`cargo-fuzz`
   （当前用确定性畸形回归替代）。

> i18n 选型偏差已关闭：UI 文案是 `crates/recraft-ui/src/i18n.rs` 的 `pick(lang, zh, en)`
> 内联对，语言选择写入 `gpui-state.json`；剩余动态诊断日志仍为英文。

## 后续优先项（预览后）

1. 动态调试与断点/跟踪（M5）。
2. 插件/脚本 API（自有 API，不做 IDAPython 兼容）。
3. SSA/phi 与更强的类型推断，提升真实样本结构化率与可读性（评估：全 SSA + phi 成本高、
   对 preview 收益有限；当前先以 SSA-lite + 可见噪声清理为主，列为预览后增强）。
4. 自动更新、MSIX 打包（签名流水线已废弃，见 [SIGNING.md](SIGNING.md)）。

## 待办编排：0.2.0 一次收口（2026-11-14 定，11-15 合并发版）

16 项 open 待办按 6 个波次收口，**全部装进 0.2.0**，每波结束都过一次发布链。开发中期按波次
给过中间版本号（0.3.x / 0.4.x），发布前统一收回：对外只发一个 0.2.0。

| 波次 | 内容 | 人日 | 版本 |
|---|---|---|---|
| W0 | 第 2 行定“删整行”、图标出 3 个方向、排期落库 | 0.5 | — |
| W1 | 字符串识别、ELF crackme 质量、签名库扩容、提示词可调、图标、第 2 行 | 14 | **0.2.0** |
| W2 | AI 自动命名、AI 对话（选中汇编/伪 C/数据） | 11 | **0.2.0** |
| W3 | 多入口循环（10 天硬停）、inline asm 收敛 | 15 | **0.2.0** |
| W4 | 中立解码抽象、ADR-015 | 5.5 | **0.2.0** |
| W5 | ARM64（先定 kill criteria） | 30 | **0.2.0** |
| W6 | UI 现代化、图标迭代（签名申请已废弃） | 15 | **0.2.0** |
| P | decbench 收口（W1 顺手） | 1 | — |

总量 ≈ 92 人日；按 DESIGN §14 的 3 天/周 ≈ 30 周，加 20% 缓冲 ≈ 37 周。

进度：

- **W1**：✅ 2026-11-14 收口（波次结束时的快照包 15.5 MiB 已被最终 0.2.0 取代，见下）。
- **W2**：两项（AI 自动命名、选中内容对话）已实现并提交待确认。
- **W3**：✅ 两项提交（多入口循环按时间盒收在 11 处并记录结论；inline asm 104 → 84）。
- **W4**：✅ 两项提交（ADR-015 选型 + 中立 `DecodedInsn` 边界，x86 输出零变化）。
- **W5**（✅ 2026-11-14 收口）：解码器（原 yaxpeax-arm，2026-11-14 切到 capstone）与中立指令已接；ELF-ARM64 可导入、
  可反汇编、可发现函数（Go 的 arm64 样本：1904 函数、45417 条指令、1954 条调用边）。
  **反汇编正确性已达标**：`scripts/compare-arm64.ps1` 抽 100 个函数与 `go tool objdump`
  逐指令比对，地址序列 100/100 一致。
  **A64 lifter 第一版**：`recraft-ir::A64Lifter` 覆盖 mov/add/sub/and/orr/eor、
  ldr/str（含 ldur/stur）、adr/adrp、movz/movn/movk、cmp/cmn/tst、b/b.cond/cbz/cbnz/bl/ret，
  寄存器用 `Reg::A64Xn` 命名空间（与 x86 互不干扰）。`scripts/measure-a64-lift.ps1`
  实测前 100 个函数：**2308 条指令里 1929 条命中建模集合（83.6%）**，高于 kill criteria 的
  60% 线——但这是"lifter 能建模的指令占比"，不等于反编译成功率。
  **A64 伪 C 已通**：`SessionView::decoded_at` 让反编译器按架构取指令，
  `pseudocode_l0_aarch64` 用 A64 lifter 产 IR、复用同一套渲染尾（帧/名称/结构化/打印）；
  样本前 50 个函数全部输出非空伪 C（0 报错）。
  2026-11-14 第二轮打磨：A64 lifter 补了 `ldrb/ldrsb/ldrh/ldrsh/ldrsw/strb/strh`、
  `lsl/lsr/asr`、`neg`、`cset`/`csel`、`stp`/`ldp`、`nop`、`adrp`（页基址），条件分支改成
  比较真实操作数、内部目标落成 `goto loc_…`，负偏移打印成 `sp - 0xc0`；函数范围改用符号表
  的 end（分析不再在 `b` 处截断）。20 个函数的 `__asm` 从 **215 行降到 56 行**。
  仍待:`tbnz/tbz`（25）、`cset` 的跨块标志（16）、`ubfx`（5）、`csinc`（2）。
  2026-11-14 第三轮：补上 `tbz`/`tbnz`（位测试分支）、`ubfx`、`csinc`，并修 `cset` 的别名
  形式（解码器给的是 `csinc xD, xzr, xzr, cond`）；20 个函数的 `__asm` 降到 **8 行**，指令
  命中率 **83.6% → 96.3%**（100 函数 2308 条里 2223 条）。剩下 8 行是 SIMD 的 `stp/ldp v`
  （解码器未区分 SIMD 寄存器号）、`mrs`、`smulh`、`br`。
  2026-11-14 第四轮：**AAPCS64** 落地——`CallAbi::Aapcs64`（x0–x7 参数、x0–x17 调用者保存）、
  反编译器按架构选 ABI、调用实参只打印已知值（不再硬塞 8 个）；同时修掉两个真实缺陷：
  `[xN, xM, lsl #s]` 索引寻址此前丢掉了索引寄存器（把 `strb w7, [x1, x3]` 渲染成
  `*(u8*)(xzr)`），`mov xD, xzr, #imm` 的 orr 别名此前取错操作数。新增 1 条索引寻址单测，
  IR 41 项全绿。
  2026-11-14 收口：**PE-ARM64** 落地——
`recraft-format` 按 COFF machine `0xAA64` 识别架构，`.pdata` 按 ARM64 的 8 字节条目（BeginAddress + 打包的函数长度）解析，`analyze_aarch64` 用它作为函数种子；新增 1.5 KB 的 PE32+ 夹具 `tests/fixtures/aarch64/tiny-arm64.exe` 与两条端到端测试（加载器 + 分析），`recraft-cli info` 显示 `PE32+ (arm64)`。A64 上 `lint` 也是 0 findings。至此验收全部满足：反汇编 100/100、指令覆盖 96.3%、golden 32 份、lint 0、无 panic。SIMD（`stp/ldp v`、`mrs`、`smulh`、`br`）按待办「SIMD 后补」仍走 `__asm`。
  2026-11-14 第五轮：**A64 golden 落地**——`scripts/make-aarch64-fixture.py` 生成 6 KB 的
  ELF64-AArch64 夹具（32 个带符号的小函数），`tests/golden/aarch64/` 存 32 份快照，测试
  `the_aarch64_fixture_matches_its_snapshots` 走「导入 → 分析 → 反编译 → 快照比对」全链路，
  `RECRAFT_UPDATE_GOLDEN=1` 可重新生成。W5 验收的「golden ≥30 函数」达成。
  质量实测（Go arm64 样本前 100 个函数）：**100/100 出非空伪 C、0 报错**，共 5130 行输出、
  `__asm` 167 行（**3.3%**，平均每函数 1.67 行）。加上指令命中率 96.3%，kill criteria 的
  「覆盖率 ≥60%」按指令口径达标。
  **口径修正（2026-11-14）**：A64 目前只有 **L0**（线性 + 标签 + `goto`），不是结构化 L2——
  块结构化器仍只吃 iced 指令，`--l1/--l2` 在 A64 上已改为回退到 L0（不再报
  "no basic blocks"）。因此 0.2.0 对 ARM64 的承诺应表述为「反汇编 + 函数/调用图 + 字符串 +
  L0 伪 C」，结构化 L2 需要中立 CFG，列为后续项；PE-ARM64、A64 lint 与 SIMD 命名已完成/已记录。
- 下一步：条件分支与块划分（把 A64 分支落成真正的 `if`/`goto` 而不是尾调用）、AAPCS64
  参数/返回、`stp`/`ldp`、然后是反编译覆盖率的正式测量与 golden。
- **P 线**：DecBench 调研收口（docs/DECBENCH.md：指标对照、提交判据、本地跑法；2026-11-14
  决定暂不公开提交）；`.github/workflows/release.yml` 就绪（tag 触发打包/校验/可选发布）。
  **代码签名已废弃（2026-11-14，用户决定）**：不申请 SignPath / Certum / Azure，发布物保持
  未签名，`SHA256SUMS.txt` 作为完整性凭据，归档见 [SIGNING.md](SIGNING.md)。
- **0.2.0 已打包（2026-11-15）**：`dist/recraft-v0.2.0-windows-x64.zip` 17.3 MiB、
  `.msi` 15.4 MiB、`SHA256SUMS.txt`；`package.ps1` / `verify-package.ps1`（506 函数）/
  `verify-msi.ps1`（21 项表断言 + 载荷与 dist 逐字节一致）/ `demo.ps1`（MCP
  `serverInfo.version` = 0.2.0）全 PASS，tag `v0.2.0`。内容为 W1–W6 全部，含 AArch64
  解码器切到 capstone、A64 的 sp/SIMD/movk 修正与图标回到 v1。
- **0.3.0 已打包（2026-11-22）**：`dist/recraft-v0.3.0-windows-x64.zip` 17.5 MiB、
  `.msi` 15.5 MiB、`SHA256SUMS.txt`；`package.ps1` / `verify-package.ps1`（506 函数）/
  `verify-msi.ps1 -SkipInstall`（25 项表断言 + 载荷与 dist 逐字节一致）/ `demo.ps1`
  （MCP `serverInfo.version` = 0.3.0）全 PASS；安装/卸载待提权复验，tag `v0.3.0` 待发。
  内容为 0.2.0 之后的 40 个提交：列表/图形/数据区按 IDA 重做、行构建下沉 `recraft-core`、
  `C`/`D`/`U`/`A` 的 item 语义、局部变量位置注释、导出窗格入口点、安装包右键动词与
  桌面快捷方式修复。
- **0.4.0 已打包并发布（2026-12-20）**：`recraft-v0.4.0-windows-x64.zip` 21.4 MiB、
  `recraft-v0.4.0-windows-x64-setup.exe` 16.4 MiB、`SHA256SUMS.txt`；
  `package.ps1 -RequireInstaller` / `verify-package.ps1` / `verify-setup.ps1`（中英文三种
  静默安装→CLI→卸载）/ `smoke-ui.ps1` / `demo.ps1` 全 PASS（CI main run 50612028206、
  Release run 50613001645 与发布 run 50615393951）；tag 与 GitHub Release 为 `v0.4.0`。
  内容为 gpui 成为唯一界面、反汇编/反编译/交叉引用与 AI 助手按 IDA 收口、有界无环局部节点
  复制 Phase 1，以及 Windows 安装包从 WiX MSI 换成 Inno Setup。
- **0.5.0 已打包并发布（2026-12-27）**：`recraft-v0.5.0-windows-x64.zip` 23.9 MiB、
  `recraft-v0.5.0-windows-x64-setup.exe` 19.3 MiB、`SHA256SUMS.txt`；Draft 资产 SHA-256 与
  `SHA256SUMS.txt` 逐项一致（Release run 52130374037：`package.ps1 -RequireInstaller` /
  `verify-package.ps1` / `verify-setup.ps1`（中英文三种静默安装→CLI→卸载）/ `smoke-ui.ps1` /
  `demo.ps1` 全 PASS）；tag 与 GitHub Release 为 `v0.5.0`（Draft 经用户确认后于 2026-12-27
  转为 Latest）。内容为 x86/x64 与 AArch64
  解码统一到 Kuna SLEIGH、AArch64 补齐 CFG/L1/L2-lite、反编译质量提升、可自定义快捷键与
  MCP 默认行为调整，并修复 `package.ps1` 的 Inno Setup `-D` 定义参数写法。
- 六波全部收口（2026-11-14）：W1–W6 全部并入 0.2.0 发布；开发中期按波次打的 0.3.x/0.4.x
  标签与产物在发布前作废。P 线的 DecBench 见上，签名已废弃。

规则：

- 每波结束过 `package.ps1` → `verify-package.ps1` → `demo.ps1`，W1 末发 **0.2.0**；
- W3 的两个时间盒任务不阻塞发版：到点没达标就记录结论、保留现状；
- W5 先写死 kill criteria（100 函数与 objdump 逐指令一致、覆盖率 ≥60% 才承诺 L2，否则反编译标 beta），再开工；
- 代码签名已于 2026-11-14 废弃（不申请任何免费/付费签名渠道），发布物保持未签名；
- 单线程推进：W3 只能插在等 CI / 等审核的空档，不与 ARM64、UI 并行。

## 明确不做（v1）

- IDA 数据库/插件/IDAPython 兼容。
- 保证伪代码可编译。
- 云端多租户/在线协作。
- 样本上传或云端分析（prompt 只在显式配置的 provider 上发送，且先脱敏）。
