# ReCraft 本地补丁：gpui-component 0.11.0

本目录是 `gpui-component` 0.11.0（Apache-2.0，上游 <https://github.com/longbridge/gpui-kit>）
的最小 vendoring 副本，仅用于承载下面这一处补丁；`Cargo.toml` 通过 `[patch.crates-io]`
指向这里。

## 改动

- `src/dock/mod.rs`：`DockSkin` 新增 `set_toolbar_menu_visible(bool, cx)`（默认 `true`，
  保持上游行为）；`SkinShared` 保存该开关。
- `src/dock/tab_panel.rs`：`render_toolbar` 仅在开关为 `true` 时绘制标题栏右侧的
  `⋯` 下拉按钮，避免 ReCraft 面板在已有标签 `×` 的情况下再多出一个重复入口。

`tests/` 与基准未收录（上游的 `[[test]]` 声明已从 `Cargo.toml` 移除）；其余源码与
`locales/` 原样保留，许可证见 `LICENSE-APACHE`。升级 `gpui-kit`/`gpui-component` 时
请先检查上游是否已提供同样的开关，若已提供则删除本目录与根 `Cargo.toml` 的 patch。
