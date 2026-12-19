# Phase 1 有界无环局部节点复制落地报告（2026-12-19）

> 依据：`docs/REPORT-2026-12-17-cfg-structuring-spike.md` §4/§6。
> 范围：`crates/recraft-decompile/src/structuring.rs`（只有这一处产品代码），以及
> `tests/golden/notepad` 中 3 个按新输出人工核对后刷新的快照。

## 1. 结果

| 样本 | 基线（结构化 / 回退 / 标签） | 落地后 | golden 变化 |
|---|---|---|---|
| notepad（`tests/golden/notepad`，506 函数） | 495/506（97.8%）/ 11 / 254 | **498/506（98.4%）/ 8 / 245** | 3 个函数（见 §4） |
| crackme（160 快照） | 462/495（93.3%）/ 33 / 185 | 与基线一致 | 0（§6 修复后 main/strpbrk 2 张，见 §6） |
| corpus | 31/31（100%） | 与基线一致 | 0 |
| corpus86 | 32/32（100%） | 与基线一致 | 0 |
| Go（3261 函数，`--max-functions 0`） | 2994/3261（91.8%）/ 267 | **2998/3261（91.9%）/ 263**（§6 后） | 60 张快照 0 变化 |

notepad 的 8 个剩余回退函数：`sub_140013150`（371 goto，保持原安全降级）、
`sub_140010f48`（9）、`sub_140011af8`（9）、`sub_140021474`（8）、
`sub_140007570`（7）、`WinMain`（4）、`sub_1400225a4`（3）、`sub_1400229e8`（2）。
本轮完全结构化的 3 个函数：`sub_140004f4c`（9→0）、`sub_14000e950`（3→0）、
`sub_1400206b4`（3→0）。`inline asm` 84→84、`switch` 14→14、最大缩进深度 52→52，
均未回归。

## 2. 实现

全部在 `Structurer`（`structuring.rs`）：

1. **按最终文本规划**：`structure()` 先正常渲染一遍；`plan_local_clones` 扫描**最终
   L1/L2 清单**里仍存在的 `goto loc_…` / `if (cond) goto loc_…`，按行地址映射回 CFG
   块，取 `ipdom[src]` 为 join。若 `target == ipdom[src]`（两臂先汇合到目标本身），
   从目标继续沿 `ipdom` 走到下一个真正的汇合边界，再从 `target` 做不越过 join 的
   闭包得到待复制区域。区域必须无环、不含跳转表/外部尾块，并满足预算。
2. **连同另一臂一起重定向**（`mutate` 前的 `ClonePlan::redirect_from`）：对纯复制
   区域，除源块的这条边外，若 `target` 正是源块分支的汇合点，还把另一臂进入
   `target` 的路径（本次只处理 `not_taken` 可达部分）一并改指同一克隆入口。
   否则另一臂会落回原位置已发射的副本，丢掉后续代码（实测 `sub_14000e950` 的
   `block 96 → 97 → 98` 形状）。
3. **克隆并重算图**：`materialize_clones` 复制 `Block`/`BlockLift`/语句地址（克隆
   共享原地址，所以不打印 `loc_…` 标签；语句地址用于 UI 行映射与变量重建），
   内部后继重映射到克隆，离开区域的边保持指向 join 原块；`apply_local_clones`
   改完边后重算 `rpo`/支配/后支配/循环。
4. **严格验收护栏**（`cloned_listing_is_better`）：只接受**彻底消除所有
   `goto loc_`**、**无重复 `loc_…` 标签**且行数不超过基线 `2× + 16` 的克隆渲染；
   否则回退到未改动基线。因此每个被改的函数都从回退变为完全结构化，不产生半成品
   重排。

### 与 spike 报告的参数差异（有意收紧）

- 单条区域预算从 16 块收紧为 **5 块**（指令预算仍 64）。16 块预算下，较大的区域
  （crackme `sub_140004f54` 的 8/13 块区域）在现有贪心发射器上会丢掉其他路径的
  汇合处理；先用实测已接受的 5 块上限（`sub_14000e950` 的尾声复制）落地。
- 函数级总克隆块数 ≤ 原块数 50% 保留；另对原始块数 >512 的函数（巨型状态机
  `sub_140013150`）直接不规划。
- 只在单次渲染（L1 或 L2 各自）内生效；不合适时该层保持基线。`RECRAFT_DISABLE_LOCAL_CLONES=1`
  可在调试时整体关闭。

## 3. 验证

- `cargo fmt --check` ✅
- `cargo clippy --workspace --all-targets -- -D warnings` ✅（仅 manifest 既有 warning）
- `cargo test --workspace` ✅（全部 `test result: ok`，无 FAILED）
- `recraft-cli lint`：notepad（`.tmp/notepad.rcraft`、`.tmp/w3-notepad.rcraft`）、
  crackme、corpus、corpus86、Go 六套 **0 findings**（L1+L2，共 1012 / 990 / 62 / 64 / 6522 文本）
- `recraft-cli metrics`：见 §1
- `recraft-cli golden --check`：notepad 仅 §4 的 3 张；crackme/corpus/corpus86/Go 全绿
  （Go `--limit 60` 快照；Go 全量指标另以 `metrics --max-functions 0` 复核）

## 4. golden diff 逐条说明（notepad，3 个文件）

- `sub_14000e950.c`（3 goto → 0）：`block 96` 的 `if (al == byte) goto loc_98` 改为
  先执行 `not_taken` 臂的 `sub_14000fe3c(rcx)`，再顺序落入复制的 `98…109` 区域
  （join `110`）；`block 29/30` 的 `goto loc_109` 改为就地复制 `109`（`eax = 0`）
  并分别落回 `110`/返回，`if (eax == 0)` 分支不再跨标签跳转。所有 `loc_` 标签与
  `goto loc_` 消失。
- `sub_140004f4c.c`（9 goto → 0）：多处共享尾声/错误返回尾（`sub_1400274a0` 后的
  `return`、`var_38` 分发）被复制进各自分支，`if (dl != 1) goto …` 的跳转改写成
  `if / else if` 嵌套；原文件末尾的 9 处标签与 goto 全删。
- `sub_1400206b4.c`（3 goto → 0）：`GetLastError` 尾、`CoTaskMemFree` 清理以及
  `GetWindowTextLengthW` 之后的打印循环全部就地复制进各分支，不再 `goto` 到共享
  出口；新增行数与 3 个区域的复制量一致。
- 其余快照：`crackme`、`corpus`、`corpus86`、Go 均无 diff。

## 5. 仍留作后续

- 大区域（6–16 块）在现有发射器上还需要先补「多臂汇合/共享出口」建模，再放宽
  `MAX_BLOCKS`；`sub_1400225a4`、`sub_1400229e8` 因此本轮未动。
- 巨型 `sub_140013150` 维持 `goto` 降级。
- 克隆区域跨越多出口返回（`Flow::Return` 尾部）的情形未在本轮放宽预算中触发，
  若要扩展预算需要先用单元测试覆盖。

## 6. 同轮待办 bug 修复（2026-12-19）

1. **`puts("[?] Hint…")` 重复（crackme `main`）**：扁平回退文本里
   `if (fgets(…) == NULL)` 跳到循环退出标签；早期 `fold_return_tail_labels` /
   `fold_last_label_tails` 把该出口的 return 尾复制进循环体，随后循环折叠又保留
   了循环后的出口，导致同一条 `puts` 出现两次且提前 `return`。
   修法（`structuring.rs`）：
   - 新增 `pending_loop_continuations`：在扁平回退文本中识别「头标签—回边—回边
     后紧跟的无条件跳转」三元组，即尚未折叠的 do-while 及其出口标签；
   - 早期两个尾复制 pass 跳过循环出口标签，把「出口是不是 `break`」留给
     `fold_loop_exit_gotos_to_break`；该 pass 现在按嵌套循环区间跳过（而不是整段
     放弃）并支持出口写成「循环后单条 `goto loc_X`」的形状；
   - 循环折叠完成后用 `fold_return_tail_labels_filtered` 只补回被延后的出口尾，
     并清理复制 return 后不可达的原出口；
   - `drop_unreachable_tails` 识别带值的 `return <value>;`（不改变原有 `return;`
     与尾调用 `return sub_…()` 的行为）。

   结果：crackme `main` 现在输出 `if (v6 == 0) break;`，`puts("[?] Hint…")` 只出现
   一次（循环之后），成功分支 `puts("[+] Correct…"); return 0;` 留在循环体内；
   L1/L2 均如此。crackme `strpbrk` 的末尾 `goto loc_…` 顺带被内联为尾调用并删除
   多余标签（快照一并刷新）。notepad、corpus、corpus86、Go 的 golden 均零变化，
   巨型 `sub_140013154` golden 不变。

2. **反汇编视图双击字符串地址无法跟随**（`workspace.rs::operand_target`）：
   旧实现只检查「直接/RIP 相对内存操作数」和分支目标，遗漏了立即数形式的地址
   （如 x86 的 `push offset aHint` / `mov [...], offset asc_…`）与索引表基址。
   现改用解码层已有的 `data_operand_addresses()`（直接/RIP 内存、索引表基址、
   地址宽度立即数），再要求目标落在映射段内；普通 `lea rcx, asc_…` 行为不变，
   原有跟随测试 `following_a_lea_operand_opens_the_string_data` 通过。
