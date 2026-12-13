# ADR-019：退役 egui，gpui-kit 成为唯一 UI

- 状态：**已接受**（2026-12-14，项目所有者决定）
- 相关：[ADR-002](ADR-002-ui-framework.md)（egui 选型）、[ADR-016](ADR-016-gpui-kit-migration.md)
  （并行迁移）、[ADR-017](ADR-017-gpui-parity-checklist.md)（功能对齐）、
  [ADR-018](ADR-018-gpui-presentation-parity.md)（表现层对齐）

## 背景

ADR-016（2026-11-29）决定平行新建 `crates/recraft-ui-gpui`、egui 侧冻结，并约定「切换默认 exe
需另行取得同意」。到 2026-12-13，ADR-017 的 A–F 22 项功能对齐与 ADR-018 的 P1–P8 表现层项都已
完成，`cargo test --manifest-path crates/recraft-ui-gpui/Cargo.toml` 92 项通过（9 项本地夹具
`#[ignore]` 单独跑也通过），release 冒烟通过。

2026-12-14，项目所有者决定：**不再保留 egui，只留 gpui**；egui 侧还能补的体验项不追平，其他功能
后续直接对标 IDA 的行为重做。本 ADR 记录这次切换。

## 决策

1. **删除 `crates/recraft-ui`（egui）源码**，把 `crates/recraft-ui-gpui` 移入产品 workspace：
   包名 `recraft-ui`、bin 仍是 `recraft`，于是 `target\debug\recraft.exe` 从此是 gpui 界面。
   egui 的 21k 行 `app.rs`、`locales/*.ftl`、Fluent/eframe/egui_dock 依赖一并删除。
2. **收编进产品 workspace**（根 `Cargo.toml` 去掉 `exclude`，只留 `spike`）：`cargo build/test/
   clippy --workspace` 与 CI 从此覆盖 GUI；`[profile.dev]` 给 gpui 系包 `opt-level = 3`
   （gpui 官方要求），workspace `rust-version` 提到 **1.90**。
3. **依赖仍钉死** `gpui-kit = "=0.11.0"`（gpui-pre 0.3.14）；升级仍是一次显式动作。
4. **一个 exe、一套发行链**：`scripts/package.ps1` 的载荷 `recraft.exe` 现在就是 gpui 版，
   `packaging/inno/recraft.iss`、`scripts/verify-package.ps1`、`scripts/verify-setup.ps1` 不变；
   删除 `package-gpui.ps1`、`verify-gpui-setup.ps1`、`packaging/inno/recraft-gpui.iss`、
   `.github/workflows/gpui-preview.yml`；`smoke-gpui.ps1` 改名 `smoke-ui.ps1`，默认路径改为
   `target\release\recraft.exe`，并接入 `package` / `installer` / `release` 三条工作流。
5. **状态文件沿用** `%LOCALAPPDATA%\ReCraft\gpui-state.json`（窗口尺寸、缩放、语言、主题、
   dock 树、最近项目、MCP 设置）。不换成新名字：换名等于让预览期用户丢状态，且 egui 的
   `layout.json` 已不再读取，没有冲突对象。
6. **界面文案去预览化**：状态栏右端、帮助→关于、日志里的「gpui-kit 预览 / ADR-017 进行中」改为
   产品字样；菜单项「关于 gpui 预览」改为「关于 ReCraft」。

## 不随本次迁移的项

以下 egui 侧行为**不再追平**，留到按 IDA 对标时重做（ADR-017 §五、ADR-018 追记十六已记录）：

- 伪代码/反汇编超长行的横向滚动（gpui `uniform_list` 没有横向虚拟化）；
- 可选格子的十六进制网格（当前是只读文本转储）；
- 跨面板的 `Ctrl+C` 约定（`CopyFocus`；gpui 标签不可选中）；
- AI 面板的「分析助手 / 结果」分组标题；
- dock 分栏宽度随 `Ctrl+=` 缩放重算（当前是像素值）；
- 标签栏在程序化切换（F 键/菜单/Tab）后高亮仍停在旧标签（gpui-kit dock 行为，内容与焦点已切对）。

## 验证（2026-12-14）

- `cargo build -p recraft-ui`：debug 通过（taproot 级依赖 ~850 包，7m38s，空 target）。
- `cargo test -p recraft-ui`：**102 passed / 0 failed / 9 ignored**（ignore 的是本地夹具用例）；
- `cargo fmt --all -- --check`：通过；
- `cargo clippy --workspace --all-targets -- -D warnings`：通过；
- `scripts/smoke-ui.ps1`：release 二进制启动并渲染一帧成功；
- `scripts/package.ps1 -NoInstaller` + `scripts/verify-package.ps1`：zip 载荷（`recraft.exe` 已是
  gpui 版）通过；
- `cargo deny check licenses bans sources` 与 `scripts/check-license.ps1`：通过（gpui 系全是
  Apache-2.0，`NOTICE.md` 已改）。

## 后果

- 只剩一个 GUI crate、一套 UI 测试基座、一条 CI 路径；代价是 GPUI 的 ~850 个包从「预览专用」
  变成主线构建成本（CI 的 Windows job 约多 5–10 分钟，缓存后更快）。
- egui 代码只存在于 git 历史（0.3.0 及更早）与 `backup/pre-0.2.0-rewrite` 分支；工作树里不再有
  任何 egui 依赖，`cargo deny` 的图形栈豁免项里也不再需要 epaint 字体许可。
- ADR-002 的测量保留为历史基线；其选型结论由 ADR-016/019 取代。
- `docs/UI.md` 的设计令牌不再绑定具体框架，实现位置指向 `crates/recraft-ui/src/{theme,metrics}.rs`。
