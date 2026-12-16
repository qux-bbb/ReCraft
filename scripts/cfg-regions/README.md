# cfg-regions — 控制流结构化 spike 原型

这是 2026-12-17「CFG 级控制流结构化」spike 的只读分析/规划原型，
不是产品发射器的一部分（独立 Python，不在 Cargo workspace 内）。

## 文件

- `plan.py`：在一个函数的 CFG 和现有 L2 输出上，规划**有界局部节点复制**：
  对一条真的被打印成 `goto loc_…` 的 CFG 边 `s -> t`，取从 `t` 出发、
  不经过 `s` 的直接后支配者 `J` 可达的区域；若区域封闭、无环、在预算内，
  就把它复制到 `s` 的这条边上。每条 goto 独立规划（重叠区域分别复制，
  不假设可以合并；这样计数是保守的），预算默认 16 块 / 64 条指令。
  `--emit-transformed` 会物化克隆 CFG 并检查结构不变量。
- `audit.py`：对给定函数输出可规约性、SCC、goto 与 CFG 的关系、缩进、
  目标块规模及 `plan.py` 的预算内结果。

## 用法

需要 Python 3.10+、已编译的 `target/debug/recraft-cli.exe`，以及一个已
`import` + `analyze` 的 notepad 工程（本机为 `.tmp/w3-notepad.rcraft`）。

```powershell
cargo build -p recraft-cli
python scripts\cfg-regions\plan.py --selftest

# 11 个未结构化函数的分类/规划表
python scripts\cfg-regions\audit.py `
  --addr 0x140004f4c --addr 0x140007570 --addr 0x14000e950 `
  --addr 0x1400101d8 --addr 0x140010f48 --addr 0x140011af8 `
  --addr 0x140013150 --addr 0x1400206b4 --addr 0x140021474 `
  --addr 0x1400225a4 --addr 0x1400229e8

# 最小无环代表样本（sub_14000e950）的局部复制计划
python scripts\cfg-regions\plan.py --project .tmp\w3-notepad.rcraft `
  --addr 0x14000e950 --emit-transformed .tmp\e950-transformed.cfg.json
```

默认预算是每条 goto 最多 16 块 / 64 条指令；可用 `--budget-blocks`、
`--budget-insns` 调整。`plan.py` 的无环拒绝（`region contains a cycle`）是有意
的：循环区域需要发射器/循环归属模型，不在这个有界原型里假装解决。

## 结论摘要（详见 `docs/REPORT-2026-12-17-cfg-structuring-spike.md`）

- 11 个函数的 CFG **全部可规约**（SCC 均有支配头，DFS 无非法后退边）：
  旧的「不可规约多入口循环需要节点复制 + 后支配区域树」前提对当前这 11 个
  函数不成立；真正的问题是当前贪心线性发射器对共享尾块/循环体归属的处理。
- 局部有界复制原型在 11 个函数上接受 30/59 条非巨型 goto；只看单条预算，
  `sub_14000e950`、`sub_1400206b4`、`sub_1400225a4`、`sub_1400229e8`
  这 4 个函数可全部脱离 goto 回退（预测结构化 495→499/506）；加上建议的
  「函数总复制块数 ≤ 原块数 50%」保护后，`sub_1400206b4`（+46/59 块）被
  拒绝，先落地 3 个函数，495→498/506。对 371 条 goto 的
  状态机 `sub_140013150` 为 **0/371**（区域全含环且复制规模中位 975 块）。
- 最小样本 `sub_14000e950`（111 块、无环、4 处 goto）上，4 条 goto 各有
  一个可接受计划（5/3/1/1 块，共 10 块/33 指令）；
  物化后 111→121 块，4 条原 goto 边全部被替换，边映射/克隆封闭性检查通过。这验证了「局部复制」
  这一步的可行性，不代表 Rust 发射器已接入。

注意：逐边累加的复制块数不是小数（例如 `sub_1400206b4` 需要 45+ 块，原函数
59 块），所以 Phase 1 除单条预算外还需要函数级总膨胀上限（见 docs 报告 §4）。
