# FAQ / 十问十答

## 1. ReCraft 是 IDA 的替代品吗？

不是兼容替代品。它是独立实现（clean-room，不使用 IDA SDK/数据库/签名库），目标是覆盖
恶意样本初筛与 CTF 场景的常用工作流。没有 IDAPython、没有 `.idb` 兼容、没有插件生态。

## 2. 反编译质量到什么程度？

伪代码是**可读但不保证可编译**的 C-like 输出，每个 token 可回溯到指令地址（DESIGN §7）。
corpus 基准：语义覆盖 97.4%、结构化成功率 100%；真实样本（notepad）覆盖 99.6%、
结构化 97.6%（494/506），crackme 92.9%（460/495），Go 二进制 91.9%（2998/3261，覆盖率 98.8%）。
复杂异常处理/不可归约控制流会回退到 `goto` 标签，这是设计
允许的降级路径。

## 3. AI 会把我的样本/伪代码发到云端吗？

默认**不联网**：只有真正调用模型的路径才需要先显式配置 provider（DeepSeek / OpenCode Go /
自定义 OpenAI 兼容端点）、endpoint 和 API key——也就是**分析助手**：GUI 的 AI 侧栏，以及 CLI 的
`recraft-cli ai ask`；未配置时会直接报错并提示配置。其它命令（import/analyze/decompile/strings/
xrefs/MCP 查询等）全程本地，不碰网络。
配置后只把问题与工具取到的函数/字符串发给模型，不发送整个样本。详见 [docs/AI.md](AI.md)。

## 4. AI 能直接改我的数据库吗？

不能。分析助手只有**只读**工具，答案里的改名/注释建议只是文字；要改库得自己按 `N`/`;`，
或使用 MCP 的写工具（默认开启，`serve-mcp --read-only` 可切为只读），每一步经 journaled
Command 总线，可 `Ctrl+Z` 撤销（DESIGN §9.1）。

## 5. 支持哪些格式？

PE32+（x64）、PE32（x86），以及 ELF32（i386）与 ELF64（x86-64）。ARM64/固件/内存 dump 在
路线图上（见 [docs/ROADMAP.md](ROADMAP.md)）。Go/Rust/C++ 运行时符号恢复已支持（pclntab、
legacy hash、MSVC demangle）。

## 6. 1 GB 样本能打开吗？

能。CLI 门禁（1 GiB overlay 样本）：导入 < 60 s、分析 < 5 s、内存 ≤ 512 MiB；实测
导入约 4 s、分析约 0.3 s、峰值 5.6 MiB（debug 构建），见 [docs/PERF.md](PERF.md)。

## 7. 打开恶意样本安全吗？

ReCraft 只做**静态解析**，不加载、不执行、不解包样本；但解析器仍处理不可信输入，安全
问题请按 [SECURITY.md](../SECURITY.md) 报告。分析时请勿把样本提交到仓库（`.gitignore`
已排除常见二进制）。

## 8. 为什么是 AGPL-3.0-only？

反编译器本身就是「可审计性」的工具：AGPL 保证任何人拿到二进制都能拿到对应源码，改了也
必须回馈，这正是这类工具该守的规则。贡献按 inbound = outbound 接受（`git commit -s` 签
DCO），不需要 CLA，也不做版权转让。

## 9. 有 MCP 吗？怎么接 OpenCode？

有。`recraft-cli serve-mcp`（不跟项目）通过 stdio 提供反汇编、伪代码、xrefs、字符串、导入/导出、
镜像元数据、调用图、字节搜索、函数摘要等只读工具与项目资源，客户端用 `open_program` 打开
PE/ELF/`.rcraft`（默认不限制可访问目录，只需服务器进程有权访问；导入上限 1 GiB。需要收紧时
可重复传 `--allow-dir DIR` 或在 MCP 面板添加限制目录，启用后只允许用户项目目录、预打开项目
目录和这些目录）；默认还提供 `rename`、`set_comment`、`set_prototype`、`apply_type`、
`define_function`、`define_struct`、`batch`、`undo` 写工具（走命令总线，每步可撤销，支持
`expected_previous` 乐观并发检查）；传 `--read-only` 后只注册只读工具。带项目启动（`serve-mcp <project>`）仍可用，只是把该项目
预打开。HTTP 形态（`--http`）同样支持空注册表与会话内 `open_program`。
接入步骤与配置示例见 [docs/MCP.md](MCP.md)（`opencode mcp add` 或 `mcp.servers`），演示脚本见
[docs/DEMO.md](DEMO.md)。

## 10. 什么时候有公开预览？

已经发布了：**0.4.0（技术预览，2026-12-20）** 的 zip / setup.exe 在
[GitHub Releases](https://github.com/qux-bbb/ReCraft/releases)，本版未签名（SmartScreen
会提示），请用 `SHA256SUMS.txt` 校验。安装器使用 Inno Setup（一个 setup.exe 带简体中文/
英文向导）；0.3.0 及更早发布的是 MSI，升级前先卸载旧 MSI。里程碑见
[docs/ROADMAP.md](ROADMAP.md)，发布检查清单见 [docs/M4.md](M4.md)。

## 11. 安装后 `recraft-cli` 提示“不是内部或外部命令”？

安装器默认会把安装目录加入系统 PATH，装完直接可用。若安装时取消了“将 recraft-cli 加入系统
PATH”（静默安装用 `/TASKS=""` 或 `/MERGETASKS="!addtopath"`），还有两条路：开始菜单
**ReCraft** 文件夹里的 **ReCraft 命令行**（打开即位于安装目录）、`Win+R` 输入
`recraft-cli`（已注册 App Paths）。zip 免安装版不注册任何东西，直接运行解压目录里的
`recraft-cli.exe`。

## 12. 卸载后为什么 `%LOCALAPPDATA%\ReCraft` 还在？

那里保存的是按用户的界面状态（`gpui-state.json` 的窗口尺寸、停靠布局、主题、缩放、语言、
最近项目、各工程上次查看的函数以及 AI/MCP 设置）。
安装器是按机器安装，卸载不会替每个用户删除个人数据；要彻底清理，卸载后手动删除该目录即可。

## 13. 「视图」和「窗口」菜单有什么区别？

「视图」是能打开的面板种类（反汇编、反编译、十六进制、函数、字符串……）；「窗口」是当前真实
打开的 dock 标签。窗口菜单列出这些打开项，当前所在的一项前打 ✓，点击即可切过去；分隔线后的
「重置布局」「关闭当前面板」也在这里（关闭的是打 ✓ 的那个）。详见 [UI 设计基线](UI.md) 的
「视图与窗口」一节。
